//! One encode, N P2P viewers. Video never enters DeviceRoom; it reaches the
//! edge only through a share's relay room, and only while a viewer that could
//! not dial directly is in it ([`super::relay`]).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, broadcast, mpsc, watch};
use tokio::task::JoinHandle;
use zeron_capture::{
    CaptureConfig, CaptureError, CaptureEvent, CaptureStream, DisplayBounds, DisplayInfo,
    EncodedVideoFrame, PixelFrame, RemoteDesktopCapture, RunningAppsSnapshot,
    ScreenCapturePermission, StagedWindow, VideoConfig, VirtualDisplay, VirtualDisplaySpec,
    available_displays, available_displays_blocking, preflight_screen_capture_permission,
    provoke_permission_entry, request_screen_capture_permission, virtual_displays_supported,
    wake_displays,
};
use zeron_computer::{ComputerError, RemoteInput, RemoteModifiers};
use zeron_proto::screen::{
    CandidateKind, FocusScreenAppParams, FocusScreenAppResult, ListDisplaysResult,
    ListScreenAppsResult, QuicOffer, ScreenApp, ScreenAppWindow, ScreenCapability, ScreenDisplay,
    ScreenPermission, ScreenRole, ScreenSnapshot, ScreenStart, ScreenViewport,
    ScreenVirtualDisplay, SessionDescription, SocketCandidate, encode_screen_sdp_relayed,
};
use zeron_screen_wire::{
    AbrController, AbrSettings, BitrateUpdate, ChainStep, ControlMessage, Datagram, DeltaChain,
    Feedback, Fragmenter, InputBatch, InputEvent, KeyframeAction, KeyframeGate, PointerButton,
    datagram_budget, modifiers as wire_modifiers,
};

use super::media::{self, MediaMessage};
use super::quic;
use super::relay::{self, HostRelay, RelaySlot};
use super::stun;

#[derive(Clone)]
pub struct ScreenHub {
    inner: Arc<Mutex<HubState>>,
    /// The host opt-in, re-read before every injected input batch so turning
    /// sharing off freezes control even before the session is torn down.
    input_allowed: Arc<AtomicBool>,
    /// Held by the one share that has a display of its own, until that display
    /// is gone. A share started while the last one is still tearing down waits
    /// here, so two displays with one identity never exist at once.
    virtual_display_slot: Arc<Mutex<()>>,
    /// Where shares' displays come from, and how a monitor is pointed at one.
    displays: Arc<dyn DisplaySystem>,
    /// Running-app discovery and single-window staging onto a virtual display.
    stager: Arc<dyn WindowStager>,
    /// This engine's edge: when set, every share also waits in a relay room
    /// for viewers that cannot reach it directly.
    relay: RelaySlot,
}

struct HubState {
    preview: Option<LiveSession>,
    share: Option<LiveSession>,
}

impl HubState {
    /// The sessions still capturing.
    fn live(&self) -> impl Iterator<Item = &LiveSession> {
        [self.preview.as_ref(), self.share.as_ref()]
            .into_iter()
            .flatten()
            .filter(|live| !live.ended())
    }
}

struct LiveSession {
    session_id: String,
    token: String,
    #[allow(dead_code)]
    role: ScreenRole,
    offer_sdp: String,
    latest_config: Arc<StdMutex<Option<VideoConfig>>>,
    fans: broadcast::Sender<FanEvent>,
    /// Latest encoded frame, one watch slot per session. A viewer that falls
    /// behind skips straight to the newest frame instead of queueing; the
    /// feedback loop's keyframe requests repair the picture after a skip.
    frames: watch::Receiver<Option<EncodedVideoFrame>>,
    /// Latest raw capture buffer, for same-process viewers only. A watch
    /// slot so at most one `ScreenCaptureKit` buffer is ever parked here.
    pixels: watch::Receiver<Option<PixelFrame>>,
    /// Set when the share shows a display made for it rather than a monitor.
    virtual_display: Option<VirtualShare>,
    /// Closed by the worker once it is done capturing, see [`Self::ended`].
    stop: mpsc::Sender<()>,
    _worker: JoinHandle<()>,
}

/// Saved original window state while staged onto a virtual display.
pub(crate) type StagedWindowState = StagedWindow;

/// The hub's end of a share's own display. The worker owns the display itself
/// ([`VirtualScreen`]), so it is removed whichever way the session ends.
struct VirtualShare {
    /// The mode the share is on, or on its way to. The worker follows it.
    wanted: watch::Sender<VirtualDisplaySpec>,
    /// The display's id right now: every resize makes a new display.
    display_id: Arc<AtomicU32>,
    /// A host monitor mirrors the display ([`FittedMirror`]).
    fitted: bool,
    /// Currently staged app window, shared with [`VirtualScreen`] so resizes
    /// refit it and teardown restores it before the virtual display goes away.
    staged: Arc<StdMutex<Option<StagedWindowState>>>,
    /// Serializes stage/unstage/refit operations on this virtual display.
    stage_lock: Arc<Mutex<()>>,
}

impl LiveSession {
    /// What `Start` answers for this session.
    fn start(&self, role: ScreenRole) -> ScreenStart {
        ScreenStart {
            session_id: self.session_id.clone(),
            role,
            offer: SessionDescription {
                typ: "offer".into(),
                sdp: self.offer_sdp.clone(),
            },
            virtual_display: self
                .virtual_display
                .as_ref()
                .map(|share| wire_virtual_display(*share.wanted.borrow())),
            fitted_mirror: self
                .virtual_display
                .as_ref()
                .is_some_and(|share| share.fitted),
        }
    }

    /// The worker stopped on its own: nobody was watching ([`Unwatched`]) or
    /// capture failed. Its offer is dead, so the hub treats the slot as empty.
    fn ended(&self) -> bool {
        self.stop.is_closed()
    }
}

/// With nobody connected by now, a new session ends itself. Covers a viewer
/// trying every candidate (3 s each) before its first frame.
const UNWATCHED_START_GRACE: Duration = Duration::from_secs(30);
/// After its last viewer leaves, a session waits this long for one to come
/// back (a reconnect, a second window) before it ends itself.
const UNWATCHED_GRACE: Duration = Duration::from_secs(10);

/// Ends a session nobody is watching. A viewer that goes away without a Stop
/// (killed, backgrounded, its relay gone) would otherwise leave the capture,
/// the encoder, the listeners and a valid token running until the engine
/// restarts.
#[derive(Default)]
struct Unwatched {
    /// When a viewer was last present, on the session's clock.
    last_watched: Option<Duration>,
}

impl Unwatched {
    /// Called on every tick; `true` once the grace has run out.
    fn expired(&mut self, watched: bool, now: Duration) -> bool {
        if watched {
            self.last_watched = Some(now);
            return false;
        }
        match self.last_watched {
            Some(last) => now.saturating_sub(last) >= UNWATCHED_GRACE,
            None => now >= UNWATCHED_START_GRACE,
        }
    }
}

/// Same-process viewers hold clones of the hub's pixel receiver
/// ([`ScreenHub::attach_local`]) and send no [`ViewerSignal`]. The hub's own
/// receiver is the one that is always there.
fn has_local_viewer(pixels: &watch::Sender<Option<PixelFrame>>) -> bool {
    pixels.receiver_count() > 1
}

/// Rare session-wide events. Frames ride the latest-frame watch slot, not
/// this broadcast, so a slow viewer can never queue stale video.
#[derive(Clone)]
pub(crate) enum FanEvent {
    Config(VideoConfig),
    CursorPosition { x: u32, y: u32, visible: bool },
    Stopped,
}

/// Upstream traffic from remote viewers, funneled to the session task, which
/// owns the capture handle: feedback drives ABR, keyframe requests force an
/// IDR. Input injection lands with the remote-control work.
#[derive(Debug)]
pub(crate) enum ViewerSignal {
    Connected {
        viewer_id: String,
        feedback_capable: bool,
    },
    Input {
        batch: zeron_screen_wire::InputBatch,
        reset_before: bool,
    },
    Feedback {
        viewer_id: String,
        feedback: zeron_screen_wire::Feedback,
    },
    FrameSent {
        keyframe: bool,
        dropped_fragments: usize,
    },
    Disconnected {
        viewer_id: String,
    },
    KeyframeRequest,
    /// A viewer's send task lost part of the reference chain its decoder
    /// holds (`skipped` frames never sent, or a frame that went out partly)
    /// and holds deltas back until the next keyframe.
    ChainBroken {
        skipped: u64,
    },
}

struct ViewerFeedbackState {
    feedback_capable: bool,
    last_seen: Duration,
    last_report_id: Option<u64>,
    pending: Option<Feedback>,
}

#[derive(Default)]
struct WireFrameSequence {
    generation_base: Option<u64>,
    last_wire_id: Option<u64>,
}

impl WireFrameSequence {
    fn begin_generation(&mut self) {
        self.generation_base = None;
    }

    fn map(&mut self, local_id: u64) -> u64 {
        let base = *self
            .generation_base
            .get_or_insert_with(|| self.last_wire_id.map_or(0, |last| last.saturating_add(1)));
        let wire_id = base.saturating_add(local_id);
        self.last_wire_id = Some(wire_id);
        wire_id
    }

    fn replay_id(&mut self) -> u64 {
        let wire_id = self.last_wire_id.map_or(0, |last| last.saturating_add(1));
        if let Some(base) = self.generation_base.as_mut() {
            *base = (*base).saturating_add(1);
        }
        self.last_wire_id = Some(wire_id);
        wire_id
    }
}

const QUALITY_DOWNSHIFT_REPORTS: u8 = 3;
const QUALITY_UPSHIFT_REPORTS: u8 = 20;
const QUALITY_CHANGE_COOLDOWN: Duration = Duration::from_secs(8);
/// Frames the host's own capture/encode stage shed in one report interval
/// before that counts as pressure. Four of thirty is the point where the
/// viewer starts seeing a stutter instead of an occasional skipped frame.
const CAPTURE_PRESSURE_DROPS: u64 = 4;

/// Why the ladder wants to change tier. The tick uses it to decide what the
/// next tier's encoder should start at: only a network-limited downshift
/// should carry the congested bitrate along, since for the other causes the
/// bitrate was never the problem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TierChange {
    /// The host cannot capture + encode this tier at its frame rate.
    CapturePressure,
    /// The viewer cannot decode or render this tier in time.
    ViewerPressure,
    /// The link cannot carry this tier even at the bitrate floor.
    NetworkPressure,
    /// Everything has been clean long enough to try the next tier up.
    Promotion,
}

#[derive(Debug)]
struct QualityLadder {
    tiers: Vec<CaptureConfig>,
    current: usize,
    pressured_reports: u8,
    healthy_reports: u8,
    last_change_at: Option<Duration>,
    /// Lowest tier this host's encoder could not sustain. Promotion stops
    /// below it for the rest of the session; without that, a healthy stretch
    /// would climb back into the tier that stuttered and the picture would
    /// oscillate every half minute.
    capture_ceiling: Option<usize>,
}

impl QualityLadder {
    fn fixed(config: CaptureConfig) -> Self {
        Self {
            tiers: vec![config],
            current: 0,
            pressured_reports: 0,
            healthy_reports: 0,
            last_change_at: None,
            capture_ceiling: None,
        }
    }

    fn share(
        display_id: Option<u32>,
        native_width: u32,
        native_height: u32,
        shows_cursor: bool,
    ) -> Self {
        Self::share_tiers(display_id, native_width, native_height, shows_cursor, false)
    }

    /// The ladder for a display made for the viewer. Those are as often
    /// portrait as not, and the tier boxes are landscape: a phone-shaped
    /// desktop squeezed into 1280 × 720 would be 370 pixels wide. So the boxes
    /// turn with the display.
    fn share_virtual(display_id: u32, spec: VirtualDisplaySpec, shows_cursor: bool) -> Self {
        Self::share_tiers(
            Some(display_id),
            spec.pixel_width(),
            spec.pixel_height(),
            shows_cursor,
            spec.height > spec.width,
        )
    }

    fn share_tiers(
        display_id: Option<u32>,
        native_width: u32,
        native_height: u32,
        shows_cursor: bool,
        portrait: bool,
    ) -> Self {
        let specs = [
            (1280, 720, 24),
            (1920, 1080, 30),
            (2560, 1440, 30),
            (
                zeron_capture::SHARE_MAX_WIDTH,
                zeron_capture::SHARE_MAX_HEIGHT,
                30,
            ),
            (
                zeron_capture::SHARE_MAX_WIDTH,
                zeron_capture::SHARE_MAX_HEIGHT,
                60,
            ),
        ];
        let mut tiers = Vec::new();
        for (max_width, max_height, fps) in specs {
            let (max_width, max_height) = if portrait {
                (max_height, max_width)
            } else {
                (max_width, max_height)
            };
            let mut config = CaptureConfig::share_quality(
                display_id,
                native_width,
                native_height,
                max_width,
                max_height,
                fps,
            );
            config.shows_cursor = shows_cursor;
            if tiers.last().is_none_or(|previous: &CaptureConfig| {
                (previous.width, previous.height, previous.fps)
                    != (config.width, config.height, config.fps)
            }) {
                tiers.push(config);
            }
        }
        let current = tiers.iter().rposition(|tier| tier.fps <= 30).unwrap_or(0);
        Self {
            tiers,
            current,
            pressured_reports: 0,
            healthy_reports: 0,
            last_change_at: None,
            capture_ceiling: None,
        }
    }

    fn current(&self) -> &CaptureConfig {
        &self.tiers[self.current]
    }

    fn abr_settings(&self) -> AbrSettings {
        AbrSettings::for_nominal(self.current().bitrate)
    }

    /// Below this a network-limited share steps down a tier rather than
    /// starving this one; the ABR itself may go lower while that happens.
    fn tier_floor_bps(&self) -> u32 {
        (self.current().bitrate / 4).clamp(500_000, 3_000_000)
    }

    /// Digests one report interval: the worst viewer's feedback plus the
    /// frames this host's capture stage shed meanwhile.
    fn observe(
        &mut self,
        feedback: &Feedback,
        current_bps: u32,
        capture_drops: u64,
        now: Duration,
    ) -> Option<(usize, TierChange)> {
        if self.tiers.len() <= 1 {
            return None;
        }
        let client_drops = u64::from(feedback.decode_dropped)
            .saturating_add(u64::from(feedback.render_dropped))
            .saturating_add(u64::from(feedback.queue_dropped));
        let client_pressure = client_drops >= 2 || feedback.decode_latency_micros >= 100_000;
        let capture_pressure = capture_drops >= CAPTURE_PRESSURE_DROPS;
        let total =
            u64::from(feedback.frames_complete).saturating_add(u64::from(feedback.frames_dropped));
        let network_pressure = feedback.frames_dropped >= 3
            && total > 0
            && u64::from(feedback.frames_dropped).saturating_mul(100) >= total.saturating_mul(20);
        let at_bitrate_floor = current_bps <= self.tier_floor_bps().saturating_mul(11) / 10;
        // Capture pressure outranks the others: a viewer starved of frames
        // reports gaps too, and this is the cause a bitrate cut cannot fix.
        let pressure = if capture_pressure {
            Some(TierChange::CapturePressure)
        } else if client_pressure {
            Some(TierChange::ViewerPressure)
        } else if network_pressure && at_bitrate_floor {
            Some(TierChange::NetworkPressure)
        } else {
            None
        };
        let healthy = feedback.frames_complete >= 10
            && feedback.frames_dropped == 0
            && feedback.stale_fragments == 0
            && feedback.inflight_frames <= 1
            && client_drops == 0
            && capture_drops == 0
            && feedback.decode_latency_micros < 50_000
            && feedback.rtt_micros.is_none_or(|rtt| rtt < 250_000)
            && current_bps >= self.current().bitrate;

        if pressure.is_some() {
            self.pressured_reports = self.pressured_reports.saturating_add(1);
            self.healthy_reports = 0;
        } else if healthy {
            self.healthy_reports = self.healthy_reports.saturating_add(1);
            self.pressured_reports = 0;
        } else {
            self.pressured_reports = 0;
            self.healthy_reports = 0;
        }

        let cooldown_elapsed = self
            .last_change_at
            .is_none_or(|last| now.saturating_sub(last) >= QUALITY_CHANGE_COOLDOWN);
        if let Some(cause) = pressure
            && cooldown_elapsed
            && self.pressured_reports >= QUALITY_DOWNSHIFT_REPORTS
            && self.current > 0
        {
            self.pressured_reports = 0;
            if cause == TierChange::CapturePressure {
                self.capture_ceiling = Some(
                    self.capture_ceiling
                        .map_or(self.current, |ceiling| ceiling.min(self.current)),
                );
            }
            return Some((self.current - 1, cause));
        }
        let promotion_allowed = self
            .capture_ceiling
            .is_none_or(|ceiling| self.current + 1 < ceiling);
        if cooldown_elapsed
            && promotion_allowed
            && self.healthy_reports >= QUALITY_UPSHIFT_REPORTS
            && self.current + 1 < self.tiers.len()
        {
            self.healthy_reports = 0;
            return Some((self.current + 1, TierChange::Promotion));
        }
        None
    }

    fn commit(&mut self, tier: usize, now: Duration) {
        self.current = tier;
        self.pressured_reports = 0;
        self.healthy_reports = 0;
        self.last_change_at = Some(now);
    }
}

/// Turns viewer input batches into synthetic macOS events on the shared
/// display. Owned by the session task so events from all viewers apply in one
/// serial order.
struct InputContext {
    injector: RemoteInput,
    bounds: DisplayBounds,
    allowed: Arc<AtomicBool>,
    held_buttons: [Option<(f32, f32)>; 3],
    held_keys: HashMap<u16, u16>,
    /// Accessibility denial is stable for the life of the session; complain
    /// once instead of once per event.
    warned: bool,
}

impl InputContext {
    fn new(bounds: DisplayBounds, allowed: Arc<AtomicBool>) -> Self {
        Self {
            injector: RemoteInput::new(),
            bounds,
            allowed,
            held_buttons: [None; 3],
            held_keys: HashMap::new(),
            warned: false,
        }
    }

    /// Normalized frame coordinates → global Quartz points on the captured
    /// display. Clamped so a viewer can never steer the cursor onto another
    /// display than the one being shared.
    fn to_quartz(&self, x: f32, y: f32) -> (f64, f64) {
        let nx = f64::from(x).clamp(0.0, 1.0);
        let ny = f64::from(y).clamp(0.0, 1.0);
        (
            nx.mul_add(self.bounds.width, self.bounds.origin_x),
            ny.mul_add(self.bounds.height, self.bounds.origin_y),
        )
    }

    fn apply(&mut self, batch: &InputBatch) {
        if !self.allowed.load(Ordering::Acquire) {
            tracing::debug!(
                sequence = batch.sequence,
                "viewer input refused: screen sharing is off on this device",
            );
            self.release_all();
            return;
        }
        for event in &batch.events {
            let result = match *event {
                InputEvent::PointerMove { x, y } => {
                    let (px, py) = self.to_quartz(x, y);
                    self.injector.pointer_move(px, py)
                }
                InputEvent::PointerButton {
                    button,
                    pressed,
                    x,
                    y,
                } => {
                    let (px, py) = self.to_quartz(x, y);
                    self.injector
                        .pointer_button(mouse_button(button), pressed, px, py)
                }
                InputEvent::Scroll { dx, dy, x, y } => {
                    let (px, py) = self.to_quartz(x, y);
                    self.injector.scroll(dx.into(), dy.into(), px, py)
                }
                InputEvent::Key {
                    keycode,
                    pressed,
                    modifiers,
                } => self
                    .injector
                    .key(keycode, pressed, remote_modifiers(modifiers)),
            };
            if result.is_ok() {
                match *event {
                    InputEvent::PointerButton {
                        button,
                        pressed,
                        x,
                        y,
                    } => {
                        self.held_buttons[pointer_button_index(button)] = pressed.then_some((x, y));
                    }
                    InputEvent::Key {
                        keycode,
                        pressed,
                        modifiers,
                    } => {
                        if pressed {
                            self.held_keys.insert(keycode, modifiers);
                        } else {
                            self.held_keys.remove(&keycode);
                        }
                    }
                    InputEvent::PointerMove { .. } | InputEvent::Scroll { .. } => {}
                }
            }
            if let Err(err) = result {
                if self.warned {
                    tracing::trace!(error = %err, "input injection failed");
                } else {
                    self.warned = true;
                    tracing::warn!(error = %err, "input injection failed; remote control inert");
                    if matches!(err, ComputerError::AccessibilityDenied) {
                        prompt_for_accessibility_once();
                    }
                }
            }
        }
    }

    fn release_all(&mut self) {
        for (index, held) in self.held_buttons.iter_mut().enumerate() {
            let Some((x, y)) = held.take() else {
                continue;
            };
            let (px, py) = (
                f64::from(x)
                    .clamp(0.0, 1.0)
                    .mul_add(self.bounds.width, self.bounds.origin_x),
                f64::from(y)
                    .clamp(0.0, 1.0)
                    .mul_add(self.bounds.height, self.bounds.origin_y),
            );
            let button = match index {
                0 => zeron_computer::MouseButton::Left,
                1 => zeron_computer::MouseButton::Right,
                _ => zeron_computer::MouseButton::Middle,
            };
            let _ = self.injector.pointer_button(button, false, px, py);
        }
        for (keycode, modifiers) in self.held_keys.drain() {
            let _ = self
                .injector
                .key(keycode, false, remote_modifiers(modifiers));
        }
    }
}

const fn pointer_button_index(button: PointerButton) -> usize {
    match button {
        PointerButton::Left => 0,
        PointerButton::Right => 1,
        PointerButton::Middle => 2,
    }
}

const fn mouse_button(button: PointerButton) -> zeron_computer::MouseButton {
    match button {
        PointerButton::Left => zeron_computer::MouseButton::Left,
        PointerButton::Right => zeron_computer::MouseButton::Right,
        PointerButton::Middle => zeron_computer::MouseButton::Middle,
    }
}

const fn remote_modifiers(bits: u16) -> RemoteModifiers {
    RemoteModifiers {
        shift: bits & wire_modifiers::SHIFT != 0,
        control: bits & wire_modifiers::CONTROL != 0,
        option: bits & wire_modifiers::OPTION != 0,
        command: bits & wire_modifiers::COMMAND != 0,
        caps_lock: bits & wire_modifiers::CAPS_LOCK != 0,
        function: bits & wire_modifiers::FUNCTION != 0,
    }
}

impl ScreenHub {
    /// A hub whose sessions always accept input from a controlling viewer.
    #[must_use]
    pub fn new() -> Self {
        Self::gated(Arc::new(AtomicBool::new(true)))
    }

    /// A hub whose sessions inject viewer input only while `input_allowed`.
    #[must_use]
    pub fn gated(input_allowed: Arc<AtomicBool>) -> Self {
        Self::gated_relayed(input_allowed, RelaySlot::default())
    }

    /// [`Self::gated`], offering the edge relay once `relay` holds an edge.
    pub(crate) fn gated_relayed(input_allowed: Arc<AtomicBool>, relay: RelaySlot) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HubState {
                preview: None,
                share: None,
            })),
            input_allowed,
            virtual_display_slot: Arc::default(),
            displays: Arc::new(SystemDisplays),
            stager: Arc::new(SystemWindowStager),
            relay,
        }
    }

    /// End every capture session this host runs.
    pub async fn stop_all(&self) {
        self.stop(ScreenRole::Preview, None).await;
        self.stop(ScreenRole::Share, None).await;
    }

    pub async fn capability(&self) -> ScreenCapability {
        match request_then_preflight() {
            Ok(ScreenCapturePermission::Granted) => {
                let count = available_displays()
                    .await
                    .map(|d| d.len() as u32)
                    .unwrap_or(0);
                ScreenCapability::granted(count)
            }
            Ok(ScreenCapturePermission::Denied) => ScreenCapability::denied(),
            Err(CaptureError::Unsupported) => ScreenCapability::unsupported(),
            Err(_) => ScreenCapability::denied(),
        }
    }

    /// Same-process viewer: subscribe to the encode fan instead of dialing TCP.
    /// Also hands back the raw-pixels watch so the viewer can paint capture
    /// buffers directly, skipping the encode/decode round trip entirely.
    pub(crate) async fn attach_local(
        &self,
        session_id: &str,
        token: &str,
    ) -> Option<(
        broadcast::Receiver<FanEvent>,
        Option<VideoConfig>,
        watch::Receiver<Option<EncodedVideoFrame>>,
        watch::Receiver<Option<PixelFrame>>,
    )> {
        let gate = self.inner.lock().await;
        let live = gate
            .live()
            .find(|live| live.session_id == session_id && live.token == token)?;
        let config = live.latest_config.lock().ok().and_then(|g| g.clone());
        Some((
            live.fans.subscribe(),
            config,
            live.frames.clone(),
            live.pixels.clone(),
        ))
    }

    pub async fn list_displays(&self) -> Result<ListDisplaysResult, CaptureError> {
        let capability = self.capability().await;
        // Needs the grant, not a monitor: a headless Mac can still be given a
        // display to share.
        let virtual_displays =
            capability.permission == ScreenPermission::Granted && virtual_displays_supported();
        // A monitor to point at the share's display: never on a headless host.
        let fitted_mirror = virtual_displays && self.displays.mirror_target(None).is_some();
        if !capability.can_share {
            return Ok(ListDisplaysResult {
                displays: Vec::new(),
                capability,
                virtual_displays,
                fitted_mirror,
            });
        }
        let displays = available_displays().await?;
        let ours = self.virtual_display_ids().await;
        Ok(ListDisplaysResult {
            displays: displays
                .into_iter()
                .map(|info| to_wire_display(info, ours.contains(&info.id)))
                .collect(),
            capability,
            virtual_displays,
            fitted_mirror,
        })
    }

    /// The displays this hub made for its live shares.
    async fn virtual_display_ids(&self) -> Vec<u32> {
        let gate = self.inner.lock().await;
        gate.live()
            .filter_map(|live| live.virtual_display.as_ref())
            .map(|share| share.display_id.load(Ordering::Acquire))
            .collect()
    }

    /// Fit a share's own display to a view that changed size. Returns the mode
    /// the share is moving to; the worker makes the display and the video
    /// follows.
    pub async fn resize_display(
        &self,
        session_id: &str,
        viewport: ScreenViewport,
    ) -> Result<ScreenVirtualDisplay, CaptureError> {
        let gate = self.inner.lock().await;
        let live = gate
            .live()
            .find(|live| live.session_id == session_id)
            .ok_or_else(|| CaptureError::Capture("unknown screen session".into()))?;
        let share = live.virtual_display.as_ref().ok_or_else(|| {
            CaptureError::Capture("this share mirrors a display and has none of its own".into())
        })?;
        let spec = display_spec(viewport);
        share.follow(spec);
        Ok(wire_virtual_display(spec))
    }

    /// Running GUI apps on this host, with whichever window is currently
    /// staged onto `session_id` (or the active share) marked `staged: true`.
    pub async fn list_apps(
        &self,
        session_id: Option<&str>,
    ) -> Result<ListScreenAppsResult, CaptureError> {
        let staged_target = {
            let gate = self.inner.lock().await;
            let live = match session_id {
                Some(id) => gate.live().find(|live| live.session_id == id),
                None => gate.share.as_ref().filter(|live| !live.ended()),
            };
            live.and_then(|live| live.virtual_display.as_ref())
                .and_then(|share| {
                    share
                        .staged
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .as_ref()
                        .map(|s| (s.pid, s.window_id))
                })
        };

        let stager = self.stager.clone();
        let snapshot = tokio::task::spawn_blocking(move || stager.list_apps())
            .await
            .map_err(|error| CaptureError::Worker(error.to_string()))??;

        let apps = snapshot
            .apps
            .into_iter()
            .map(|app| {
                let app_matches = staged_target.is_some_and(|(spid, _)| spid == app.pid);
                let staged_wid = staged_target.and_then(|(_, wid)| wid);
                let windows = app
                    .windows
                    .into_iter()
                    .enumerate()
                    .map(|(idx, win)| {
                        let staged = app_matches
                            && match staged_wid {
                                Some(wid) => win.window_id == wid,
                                None => idx == 0,
                            };
                        ScreenAppWindow {
                            window_id: win.window_id,
                            title: win.title,
                            width: win.width,
                            height: win.height,
                            minimized: win.minimized,
                            staged,
                        }
                    })
                    .collect();
                ScreenApp {
                    pid: app.pid,
                    bundle_id: app.bundle_id,
                    name: app.name,
                    active: app.active,
                    icon_png: app.icon_png,
                    windows,
                }
            })
            .collect();

        Ok(ListScreenAppsResult {
            apps,
            accessibility_granted: snapshot.accessibility_granted,
        })
    }

    /// Stage one application window onto the live virtual-display share named
    /// by `params.session_id`, or restore the currently staged window when
    /// `params.pid` is `None`.
    pub async fn focus_app(
        &self,
        params: FocusScreenAppParams,
    ) -> Result<FocusScreenAppResult, CaptureError> {
        let (display_id, staged_slot, stage_lock) = {
            let gate = self.inner.lock().await;
            let live = gate
                .live()
                .find(|live| live.session_id == params.session_id)
                .ok_or_else(|| CaptureError::Capture("unknown screen session".into()))?;
            let share = live.virtual_display.as_ref().ok_or_else(|| {
                CaptureError::Capture("app mode requires a virtual-display screen share".into())
            })?;
            (
                share.display_id.clone(),
                share.staged.clone(),
                share.stage_lock.clone(),
            )
        };

        let _stage_guard = stage_lock.lock().await;

        let Some(pid) = params.pid else {
            let previous = staged_slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(prev) = previous {
                let stager = self.stager.clone();
                tokio::task::spawn_blocking(move || stager.restore_window(&prev))
                    .await
                    .map_err(|error| CaptureError::Worker(error.to_string()))??;
            }
            return Ok(FocusScreenAppResult {
                staged: false,
                pid: None,
                window_id: None,
                title: None,
                app_name: None,
            });
        };

        let existing = staged_slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let is_same_request = existing.as_ref().is_some_and(|prev| {
            prev.pid == pid && (params.window_id.is_none() || params.window_id == prev.window_id)
        });

        let preserved_original = if is_same_request {
            existing
        } else {
            let previous = staged_slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(prev) = previous {
                let stager = self.stager.clone();
                tokio::task::spawn_blocking(move || stager.restore_window(&prev))
                    .await
                    .map_err(|error| CaptureError::Worker(error.to_string()))??;
            }
            None
        };

        let target_display = display_id.load(Ordering::Acquire);
        let stager = self.stager.clone();
        let requested_wid = params.window_id;
        let mut next = tokio::task::spawn_blocking(move || {
            stager.stage_window(pid, requested_wid, target_display)
        })
        .await
        .map_err(|error| CaptureError::Worker(error.to_string()))??;

        if let Some(prev) = preserved_original {
            let same_window = prev.window_id.is_none()
                || next.window_id.is_none()
                || prev.window_id == next.window_id;
            if same_window {
                // Preserve the original pre-staging Mac frame and minimized state.
                next.original_x = prev.original_x;
                next.original_y = prev.original_y;
                next.original_width = prev.original_width;
                next.original_height = prev.original_height;
                next.was_minimized = prev.was_minimized;
            } else {
                // `window_id: None` resolved to a different window of the same app;
                // restore the old window so it is not left on the virtual display.
                let stager = self.stager.clone();
                let _ = tokio::task::spawn_blocking(move || stager.restore_window(&prev)).await;
            }
        }

        let result = FocusScreenAppResult {
            staged: true,
            pid: Some(next.pid),
            window_id: next.window_id,
            title: next.title.clone(),
            app_name: next.app_name.clone(),
        };
        *staged_slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(next);
        Ok(result)
    }

    /// Starts (or joins) the role's session. With a `viewport`, a share gets a
    /// display made to fit that view instead of mirroring `display_id`; hosts
    /// that cannot make one mirror as if it had not been asked, and the reply
    /// says which happened. With `fit_physical` as well, the monitor named by
    /// `display_id` (else the main one) mirrors that display while the share
    /// runs, so the host's own desktop is what the viewer gets, in its shape.
    pub async fn start(
        &self,
        role: ScreenRole,
        display_id: Option<u32>,
        viewport: Option<ScreenViewport>,
        fit_physical: bool,
    ) -> Result<ScreenStart, CaptureError> {
        if matches!(request_then_preflight()?, ScreenCapturePermission::Denied) {
            return Err(CaptureError::PermissionDenied);
        }
        let _ = wake_displays().await;
        // A preview is a thumbnail of a monitor; only a share gets its own.
        let wanted = viewport
            .filter(|_| matches!(role, ScreenRole::Share) && virtual_displays_supported())
            .map(display_spec);

        let mut gate = self.inner.lock().await;
        if let Some(live) = slot(&mut gate, role).as_ref() {
            // One encode, N viewers: a second Start joins what is running. A
            // share already on its own display follows the newest view; one
            // mirroring a monitor stays as it is, and the reply says so.
            if let (Some(spec), Some(share)) = (wanted, live.virtual_display.as_ref()) {
                share.follow(spec);
            }
            return Ok(live.start(role));
        }
        drop(gate);

        let virtual_screen = match wanted {
            Some(spec) => {
                // Headless, there is no monitor to fit: a plain new display.
                let physical = fit_physical
                    .then(|| self.displays.mirror_target(display_id))
                    .flatten();
                Some(
                    VirtualScreen::create(
                        spec,
                        physical,
                        self.displays.clone(),
                        self.stager.clone(),
                        self.virtual_display_slot.clone(),
                    )
                    .await?,
                )
            }
            None => None,
        };
        let display_id = virtual_screen
            .as_ref()
            .map_or(display_id, |screen| Some(screen.display_id()));

        // Where the captured display sits in the global Quartz plane; viewer
        // input arrives normalized to the frame and lands inside this rect.
        let display_bounds = zeron_capture::display_point_bounds(display_id).ok();
        let controllable = matches!(role, ScreenRole::Share) && display_bounds.is_some();
        // Controlling viewers draw their own pointer (the macOS viewer's
        // native cursor, the iOS virtual cursor). Baking the host cursor into
        // the video would put a second, latency-lagged pointer on every frame.
        let quality = match (role, virtual_screen.as_ref()) {
            (ScreenRole::Preview, _) => QualityLadder::fixed(CaptureConfig::preview(display_id)),
            (ScreenRole::Share, Some(screen)) => {
                QualityLadder::share_virtual(screen.display_id(), screen.spec(), !controllable)
            }
            (ScreenRole::Share, None) => {
                let (width, height) = native_size(display_id);
                QualityLadder::share(display_id, width, height, !controllable)
            }
        };
        let config = quality.current().clone();
        let (capture, stream) = RemoteDesktopCapture::start(config).await?;
        // Capture restarts replace ScreenCaptureKit's own pixel watch. Bridge
        // through one stable slot so same-process viewers survive a tier move.
        let (pixel_tx, pixels) = watch::channel(None);
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))
            .await
            .map_err(|e| CaptureError::Worker(e.to_string()))?;
        let local_port = listener
            .local_addr()
            .map_err(|e| CaptureError::Worker(e.to_string()))?
            .port();
        let quic_host = match quic::start_host(local_port).await {
            Ok(host) => Some(host),
            Err(err) => {
                tracing::warn!(error = %err, "screen quic listener unavailable, tcp only");
                None
            }
        };
        let quic_offer = quic_host.as_ref().map(|host| QuicOffer {
            port: host.port,
            cert_sha256_hex: host.cert_sha256_hex.clone(),
            srflx: host.srflx,
        });
        if let Some(srflx) = quic_host.as_ref().and_then(|host| host.srflx) {
            stun::remember_reflexive(*srflx.ip());
        }

        let session_id = crate::new_id();
        let token = crate::new_id();
        let candidates = gather_candidates(local_port).await;
        let relay = relay::current(&self.relay).and_then(|config| {
            let url = config.session_url(&session_id)?;
            Some((url, config.tokens()))
        });
        let sdp = encode_screen_sdp_relayed(
            &session_id,
            &token,
            local_port,
            quic_offer.as_ref(),
            &candidates,
            relay.as_ref().map(|(url, _)| url.as_str()),
        );
        let (fan_tx, _) = broadcast::channel(16);
        let (frame_tx, frame_rx) = watch::channel(None);
        let (stop_tx, stop_rx) = mpsc::channel(1);
        let latest_config = Arc::new(StdMutex::new(None));
        // Remote control is a share-role affordance: a preview session mirrors
        // this machine's own screen and never accepts viewer input.
        let input_ctx = display_bounds
            .filter(|_| controllable)
            .map(|bounds| InputContext::new(bounds, self.input_allowed.clone()));
        let virtual_display = virtual_screen.as_ref().map(VirtualScreen::share);
        let worker = spawn_session(
            capture,
            stream,
            listener,
            quic_host.map(|host| host.endpoint),
            relay,
            token.clone(),
            fan_tx.clone(),
            frame_tx,
            pixel_tx,
            quality,
            input_ctx,
            virtual_screen,
            latest_config.clone(),
            stop_rx,
        );

        let live = LiveSession {
            session_id,
            token,
            role,
            offer_sdp: sdp,
            latest_config,
            fans: fan_tx,
            frames: frame_rx,
            pixels,
            virtual_display,
            stop: stop_tx,
            _worker: worker,
        };
        let start = live.start(role);
        let mut gate = self.inner.lock().await;
        *slot(&mut gate, role) = Some(live);
        Ok(start)
    }

    /// Grab one keyframe and stop. Nothing is registered in [`HubState`]: the
    /// capture exists for the length of this call, so a caller that walks away
    /// cannot leave an encoder running.
    pub async fn snapshot(&self, display_id: Option<u32>) -> Result<ScreenSnapshot, CaptureError> {
        if matches!(request_then_preflight()?, ScreenCapturePermission::Denied) {
            return Err(CaptureError::PermissionDenied);
        }
        let _ = wake_displays().await;
        let (mut capture, mut stream) =
            RemoteDesktopCapture::start(CaptureConfig::preview(display_id)).await?;
        let grabbed = tokio::time::timeout(SNAPSHOT_DEADLINE, first_keyframe(&mut stream)).await;
        let _ = capture.stop().await;
        grabbed.unwrap_or_else(|_| {
            Err(CaptureError::Capture(
                "timed out waiting for a frame".into(),
            ))
        })
    }

    pub async fn stop(&self, role: ScreenRole, session_id: Option<&str>) {
        let mut gate = self.inner.lock().await;
        let take = match slot(&mut gate, role).as_ref() {
            Some(live) if session_id.is_none_or(|id| id == live.session_id) => {
                slot(&mut gate, role).take()
            }
            _ => None,
        };
        drop(gate);
        if let Some(live) = take {
            let _ = live.stop.try_send(());
        }
    }

    pub async fn apply_answer(&self, session_id: &str, _sdp: &str) -> bool {
        let gate = self.inner.lock().await;
        gate.live().any(|live| live.session_id == session_id)
    }

    pub async fn apply_ice(&self, session_id: &str) -> bool {
        self.apply_answer(session_id, "").await
    }
}

impl Default for ScreenHub {
    fn default() -> Self {
        Self::new()
    }
}

/// A still that has not arrived by now is reported as a failure — Home would
/// rather show nothing than hold a spinner open.
const SNAPSHOT_DEADLINE: Duration = Duration::from_secs(6);

/// First decodable frame: a keyframe plus the parameter sets that precede it.
async fn first_keyframe(stream: &mut CaptureStream) -> Result<ScreenSnapshot, CaptureError> {
    let mut config: Option<VideoConfig> = None;
    while let Some(event) = stream.recv().await {
        match event {
            CaptureEvent::VideoConfig(next) => config = Some(next),
            CaptureEvent::Frame(frame) if frame.keyframe => {
                let Some(config) = config.as_ref() else {
                    continue;
                };
                return Ok(ScreenSnapshot {
                    codec: super::media::codec_name(config.codec).into(),
                    width: config.width,
                    height: config.height,
                    pts_micros: frame.pts_micros,
                    keyframe: true,
                    data: BASE64.encode(&frame.data),
                    parameter_sets: config
                        .parameter_sets
                        .iter()
                        .map(|set| BASE64.encode(set))
                        .collect(),
                });
            }
            CaptureEvent::Frame(_) | CaptureEvent::CursorPosition { .. } => {}
            CaptureEvent::Error(err) => return Err(err),
            CaptureEvent::Stopped => break,
        }
    }
    Err(CaptureError::Capture(
        "capture ended before a keyframe".into(),
    ))
}

/// The role's slot. A session that ended on its own leaves it empty, so the
/// next Start captures afresh instead of handing out a dead offer.
fn slot(state: &mut HubState, role: ScreenRole) -> &mut Option<LiveSession> {
    let slot = match role {
        ScreenRole::Preview => &mut state.preview,
        ScreenRole::Share => &mut state.share,
    };
    if slot.as_ref().is_some_and(LiveSession::ended) {
        *slot = None;
    }
    slot
}

/// Like Screen Recording, macOS only lists this executable under
/// Accessibility once it asks. `AXIsProcessTrustedWithOptions` with the
/// prompt option creates the (unchecked) entry and shows the system dialog on
/// the host's display, so the person at the Mac has something to toggle
/// instead of an empty list. Once per process: the dialog is modal-ish and a
/// refusal must not spawn one per input batch.
fn prompt_for_accessibility_once() {
    static PROMPTED: AtomicBool = AtomicBool::new(false);
    if !PROMPTED.swap(true, Ordering::AcqRel) {
        let _ = zeron_computer::request_accessibility_permission();
    }
}

fn request_then_preflight() -> Result<ScreenCapturePermission, CaptureError> {
    match preflight_screen_capture_permission() {
        Ok(ScreenCapturePermission::Granted) => Ok(ScreenCapturePermission::Granted),
        Ok(ScreenCapturePermission::Denied) => {
            // CGRequestScreenCaptureAccess can show a prompt without adding
            // this executable to System Settings. ScreenCaptureKit must
            // actually reach the window server once for macOS to create the
            // Screen Recording list entry. Do that only once per process:
            // capability polling must stay cheap after a refusal.
            static PROVOKED: AtomicBool = AtomicBool::new(false);
            if !PROVOKED.swap(true, Ordering::AcqRel) {
                let _ = provoke_permission_entry();
            }
            request_screen_capture_permission()
        }
        Err(err) => Err(err),
    }
}

fn to_wire_display(info: DisplayInfo, is_virtual: bool) -> ScreenDisplay {
    ScreenDisplay {
        id: info.id,
        width: info.width,
        height: info.height,
        is_default: info.is_default,
        is_virtual,
    }
}

/// The display a viewer's view gets: life-size for a desktop window, the
/// denser handheld rule otherwise.
fn display_spec(view: ScreenViewport) -> VirtualDisplaySpec {
    if view.desktop {
        VirtualDisplaySpec::for_desktop_view(view.width, view.height)
    } else {
        VirtualDisplaySpec::for_view(view.width, view.height)
    }
}

const fn wire_virtual_display(spec: VirtualDisplaySpec) -> ScreenVirtualDisplay {
    ScreenVirtualDisplay {
        width: spec.width,
        height: spec.height,
        scale: VirtualDisplaySpec::SCALE,
    }
}

impl VirtualShare {
    /// Ask the worker for `spec`. Asking for what it already has wakes nobody.
    fn follow(&self, spec: VirtualDisplaySpec) {
        self.wanted.send_if_modified(|wanted| {
            let changed = *wanted != spec;
            *wanted = spec;
            changed
        });
    }

    #[allow(dead_code)]
    fn display_id(&self) -> u32 {
        self.display_id.load(Ordering::Acquire)
    }
}

/// Host running-app inspection and single-window staging onto a virtual
/// display. Every call may block (AppKit / Accessibility IPC); callers run
/// them off the async executor.
pub(crate) trait WindowStager: Send + Sync + 'static {
    fn list_apps(&self) -> Result<RunningAppsSnapshot, CaptureError>;
    fn stage_window(
        &self,
        pid: i32,
        window_id: Option<u32>,
        display_id: u32,
    ) -> Result<StagedWindow, CaptureError>;
    fn refit_window(&self, staged: &StagedWindow, display_id: u32) -> Result<(), CaptureError>;
    fn restore_window(&self, staged: &StagedWindow) -> Result<(), CaptureError>;
}

/// This machine's `zeron_capture` app-window backend.
struct SystemWindowStager;

impl WindowStager for SystemWindowStager {
    fn list_apps(&self) -> Result<RunningAppsSnapshot, CaptureError> {
        zeron_capture::list_running_apps()
    }

    fn stage_window(
        &self,
        pid: i32,
        window_id: Option<u32>,
        display_id: u32,
    ) -> Result<StagedWindow, CaptureError> {
        zeron_capture::stage_window_on_display(pid, window_id, display_id)
    }

    fn refit_window(&self, staged: &StagedWindow, display_id: u32) -> Result<(), CaptureError> {
        zeron_capture::refit_staged_window(staged, display_id)
    }

    fn restore_window(&self, staged: &StagedWindow) -> Result<(), CaptureError> {
        zeron_capture::restore_staged_window(staged)
    }
}

/// How long a new display may take to reach `ScreenCaptureKit`'s list after
/// the window server reports it online. Usually the next poll.
const VIRTUAL_DISPLAY_LISTED_TIMEOUT: Duration = Duration::from_secs(5);
const VIRTUAL_DISPLAY_LISTED_POLL: Duration = Duration::from_millis(100);

/// A display a share made. Dropping it removes the display.
pub(crate) trait MadeDisplay: Send {
    fn display_id(&self) -> u32;
}

impl MadeDisplay for VirtualDisplay {
    fn display_id(&self) -> u32 {
        Self::display_id(self)
    }
}

/// The host's displays as a share uses them: making its own, and pointing a
/// monitor at it. Every call may block; callers run them off the executor.
pub(crate) trait DisplaySystem: Send + Sync + 'static {
    fn create(&self, spec: VirtualDisplaySpec) -> Result<Box<dyn MadeDisplay>, CaptureError>;
    /// The display is in `ScreenCaptureKit`'s list, so it can be captured.
    fn capturable(&self, display_id: u32) -> bool;
    /// The monitor a fitted mirror takes over; `None` when headless.
    fn mirror_target(&self, requested: Option<u32>) -> Option<u32>;
    fn mirror(&self, physical: u32, onto: u32) -> Result<(), CaptureError>;
    fn unmirror(&self, physical: u32) -> Result<(), CaptureError>;
}

/// This machine's window server.
struct SystemDisplays;

impl DisplaySystem for SystemDisplays {
    fn create(&self, spec: VirtualDisplaySpec) -> Result<Box<dyn MadeDisplay>, CaptureError> {
        Ok(Box::new(VirtualDisplay::create(spec)?))
    }

    fn capturable(&self, display_id: u32) -> bool {
        // `NoDisplays` is the ordinary answer on a headless Mac until the new
        // display is listed, so errors here only mean "not yet".
        available_displays_blocking()
            .is_ok_and(|displays| displays.iter().any(|display| display.id == display_id))
    }

    fn mirror_target(&self, requested: Option<u32>) -> Option<u32> {
        zeron_capture::mirror_target_display(requested)
    }

    fn mirror(&self, physical: u32, onto: u32) -> Result<(), CaptureError> {
        zeron_capture::mirror_display(physical, onto)
    }

    fn unmirror(&self, physical: u32) -> Result<(), CaptureError> {
        zeron_capture::unmirror_display(physical)
    }
}

/// One of the host's monitors showing a share's display ("Mirror, fitted"):
/// the monitor letterboxes the viewer-shaped desktop while the share runs.
///
/// The monitor is pointed back at its own desktop before the display it
/// mirrors goes, on every path: [`VirtualScreen`] releases this first, and
/// dropping it releases it too.
struct FittedMirror {
    physical: u32,
    /// The display mirrored right now; `None` while between displays.
    onto: Option<u32>,
    displays: Arc<dyn DisplaySystem>,
}

impl FittedMirror {
    /// Blocking. A refused or half-applied configuration is undone, so the
    /// monitor never stays pointed at a display that may be about to go.
    fn attach(&mut self, onto: u32) -> Result<(), CaptureError> {
        self.detach();
        match self.displays.mirror(self.physical, onto) {
            Ok(()) => {
                tracing::info!(
                    physical = self.physical,
                    display = onto,
                    "screen share: monitor mirrors the share's display"
                );
                self.onto = Some(onto);
                Ok(())
            }
            Err(err) => {
                tracing::warn!(
                    physical = self.physical,
                    display = onto,
                    error = %err,
                    "screen share: monitor would not mirror the share's display"
                );
                if let Err(err) = self.displays.unmirror(self.physical) {
                    tracing::warn!(physical = self.physical, error = %err, "screen share: monitor revert failed");
                }
                Err(err)
            }
        }
    }

    /// Blocking. The monitor shows its own desktop again.
    fn detach(&mut self) {
        let Some(onto) = self.onto.take() else {
            return;
        };
        match self.displays.unmirror(self.physical) {
            Ok(()) => tracing::info!(
                physical = self.physical,
                display = onto,
                "screen share: monitor reverted to its own desktop"
            ),
            Err(err) => tracing::warn!(
                physical = self.physical,
                display = onto,
                error = %err,
                "screen share: monitor revert failed"
            ),
        }
    }
}

impl Drop for FittedMirror {
    fn drop(&mut self) {
        self.detach();
    }
}

/// A share's own display, held by the session worker.
///
/// The display is removed when this is dropped: at the end of the worker, on
/// every path out of it, and when the runtime drops the worker at shutdown. If
/// the process dies instead, the window server removes it, and a monitor
/// mirroring it goes back to its own desktop.
struct VirtualScreen {
    /// Declared before `display`, so it is released first.
    mirror: Option<FittedMirror>,
    /// `None` only inside [`Self::replace`], between the old display and the new.
    display: Option<Box<dyn MadeDisplay>>,
    spec: VirtualDisplaySpec,
    wanted: watch::Receiver<VirtualDisplaySpec>,
    /// The hub's handle is a clone of this, so `wanted` never closes.
    wanted_tx: watch::Sender<VirtualDisplaySpec>,
    display_id: Arc<AtomicU32>,
    displays: Arc<dyn DisplaySystem>,
    stager: Arc<dyn WindowStager>,
    staged: Arc<StdMutex<Option<StagedWindowState>>>,
    stage_lock: Arc<Mutex<()>>,
    /// Declared last: released only once `display` has been dropped.
    _slot: tokio::sync::OwnedMutexGuard<()>,
}

impl VirtualScreen {
    /// A display of `spec`, with the monitor `physical` mirroring it when
    /// given. If the mirror cannot be set up the display goes too.
    async fn create(
        spec: VirtualDisplaySpec,
        physical: Option<u32>,
        displays: Arc<dyn DisplaySystem>,
        stager: Arc<dyn WindowStager>,
        slot: Arc<Mutex<()>>,
    ) -> Result<Self, CaptureError> {
        let slot = slot.lock_owned().await;
        let display = make_virtual_display(&displays, None, spec).await?;
        let (wanted_tx, wanted) = watch::channel(spec);
        let mut screen = Self {
            mirror: physical.map(|physical| FittedMirror {
                physical,
                onto: None,
                displays: displays.clone(),
            }),
            display_id: Arc::new(AtomicU32::new(display.display_id())),
            display: Some(display),
            spec,
            wanted,
            wanted_tx,
            displays,
            stager,
            staged: Arc::new(StdMutex::new(None)),
            stage_lock: Arc::new(Mutex::new(())),
            _slot: slot,
        };
        if let Err(err) = screen.attach_mirror().await {
            screen.remove().await;
            return Err(err);
        }
        Ok(screen)
    }

    fn share(&self) -> VirtualShare {
        VirtualShare {
            wanted: self.wanted_tx.clone(),
            display_id: self.display_id.clone(),
            fitted: self.mirror.is_some(),
            staged: self.staged.clone(),
            stage_lock: self.stage_lock.clone(),
        }
    }

    fn display_id(&self) -> u32 {
        self.display_id.load(Ordering::Acquire)
    }

    const fn spec(&self) -> VirtualDisplaySpec {
        self.spec
    }

    /// Swaps the display for one of `spec`. There is no resizing a virtual
    /// display in place, so the old one goes first and the new one has a new
    /// id; a monitor mirroring the old one is reverted first and pointed at
    /// the new one after, and any staged window is refitted onto the new
    /// display. On failure the session must end.
    async fn replace(&mut self, spec: VirtualDisplaySpec) -> Result<(), CaptureError> {
        self.detach_mirror().await;
        let display = make_virtual_display(&self.displays, self.display.take(), spec).await?;
        let new_id = display.display_id();
        self.display_id.store(new_id, Ordering::Release);
        self.display = Some(display);
        self.spec = spec;
        self.attach_mirror().await?;
        self.refit_staged(new_id).await;
        Ok(())
    }

    async fn refit_staged(&mut self, display_id: u32) {
        let _guard = self.stage_lock.lock().await;
        let staged = self
            .staged
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(staged) = staged else {
            return;
        };
        let stager = self.stager.clone();
        match tokio::task::spawn_blocking(move || stager.refit_window(&staged, display_id)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                tracing::warn!(
                    display_id,
                    error = %err,
                    "screen share: failed to refit staged window onto resized display"
                );
            }
            Err(err) => {
                tracing::warn!(
                    display_id,
                    error = %err,
                    "screen share: staged window refit worker failed"
                );
            }
        }
    }

    /// Points the monitor, if this share has one, at the current display.
    async fn attach_mirror(&mut self) -> Result<(), CaptureError> {
        let Some(mut mirror) = self.mirror.take() else {
            return Ok(());
        };
        let onto = self.display_id();
        let (mirror, attached) = tokio::task::spawn_blocking(move || {
            let attached = mirror.attach(onto);
            (mirror, attached)
        })
        .await
        .map_err(|error| CaptureError::Worker(error.to_string()))?;
        self.mirror = Some(mirror);
        attached
    }

    async fn detach_mirror(&mut self) {
        let Some(mut mirror) = self.mirror.take() else {
            return;
        };
        if let Ok(mirror) = tokio::task::spawn_blocking(move || {
            mirror.detach();
            mirror
        })
        .await
        {
            self.mirror = Some(mirror);
        }
    }

    /// Restores any staged window, reverts the monitor, then removes the
    /// display, without parking an executor thread on any of them.
    async fn remove(mut self) {
        let staged = self
            .staged
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let stager = self.stager.clone();
        let mirror = self.mirror.take();
        let display = self.display.take();
        let _ = tokio::task::spawn_blocking(move || {
            if let Some(staged) = staged
                && let Err(err) = stager.restore_window(&staged)
            {
                tracing::warn!(
                    pid = staged.pid,
                    error = %err,
                    "screen share: failed to restore staged window on stop"
                );
            }
            drop(mirror);
            drop(display);
        })
        .await;
    }
}

impl Drop for VirtualScreen {
    fn drop(&mut self) {
        let staged = self
            .staged
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(staged) = staged
            && let Err(err) = self.stager.restore_window(&staged)
        {
            tracing::warn!(
                pid = staged.pid,
                error = %err,
                "screen share: failed to restore staged window on drop"
            );
        }
    }
}

/// Drops `old`, creates a display of `spec`, and waits until it can be
/// captured.
async fn make_virtual_display(
    displays: &Arc<dyn DisplaySystem>,
    old: Option<Box<dyn MadeDisplay>>,
    spec: VirtualDisplaySpec,
) -> Result<Box<dyn MadeDisplay>, CaptureError> {
    let system = displays.clone();
    let display = tokio::task::spawn_blocking(move || {
        drop(old);
        system.create(spec)
    })
    .await
    .map_err(|error| CaptureError::Worker(error.to_string()))??;
    let id = display.display_id();
    let deadline = Instant::now() + VIRTUAL_DISPLAY_LISTED_TIMEOUT;
    loop {
        let system = displays.clone();
        let listed = tokio::task::spawn_blocking(move || system.capturable(id))
            .await
            .unwrap_or(false);
        if listed {
            return Ok(display);
        }
        if Instant::now() >= deadline {
            let _ = tokio::task::spawn_blocking(move || drop(display)).await;
            return Err(CaptureError::Capture(
                "the new display never became available to capture".into(),
            ));
        }
        tokio::time::sleep(VIRTUAL_DISPLAY_LISTED_POLL).await;
    }
}

/// Resolves when the share's display should change size. Never, for a share
/// that mirrors a monitor.
async fn wanted_spec_changed(screen: Option<&mut VirtualScreen>) -> VirtualDisplaySpec {
    let Some(screen) = screen else {
        return std::future::pending().await;
    };
    loop {
        // Cannot fail: the screen holds a sender of its own.
        let _ = screen.wanted.changed().await;
        let wanted = *screen.wanted.borrow_and_update();
        if wanted != screen.spec {
            return wanted;
        }
    }
}

fn native_size(display_id: Option<u32>) -> (u32, u32) {
    zeron_capture::native_display_pixel_size(display_id).unwrap_or((1920, 1080))
}

async fn gather_candidates(port: u16) -> Vec<SocketCandidate> {
    let mut out = Vec::new();
    let mut seen = HashMap::new();
    if let Ok(ifaces) = local_ipv4s() {
        for ip in ifaces {
            seen.insert(ip, ());
            out.push(SocketCandidate {
                ip: ip.to_string(),
                port,
                kind: CandidateKind::Host,
            });
        }
    }
    if !out.iter().any(|c| c.ip == Ipv4Addr::LOCALHOST.to_string()) {
        out.insert(
            0,
            SocketCandidate {
                ip: Ipv4Addr::LOCALHOST.to_string(),
                port,
                kind: CandidateKind::Host,
            },
        );
    }
    out.sort_by_key(|c| match (c.ip.as_str() == "127.0.0.1", c.kind) {
        (true, CandidateKind::Host) => 0u8,
        (_, CandidateKind::Host) => 1,
        (_, CandidateKind::Srflx) => 2,
    });
    let gather_started = std::time::Instant::now();
    if let Some(srflx) = stun::reflexive_ipv4_bounded().await {
        if seen.insert(srflx, ()).is_none() {
            out.push(SocketCandidate {
                ip: srflx.to_string(),
                port,
                kind: CandidateKind::Srflx,
            });
        }
    }
    tracing::info!(
        target: "screen_share_connect",
        phase = "gather_candidates",
        candidates = out.len(),
        elapsed_ms = gather_started.elapsed().as_millis() as u64,
        "screen setup phase"
    );
    out
}

fn local_ipv4s() -> std::io::Result<Vec<Ipv4Addr>> {
    use std::net::UdpSocket;
    // UDP connect does not send packets; it picks the outbound interface.
    let probe = UdpSocket::bind("0.0.0.0:0")?;
    probe.connect("8.8.8.8:80")?;
    let default = match probe.local_addr()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() => Some(ip),
        _ => None,
    };

    let mut addresses = interface_ipv4s();
    if let Some(default) = default {
        addresses.push(default);
    }
    addresses.push(Ipv4Addr::LOCALHOST);
    addresses.sort_by_key(|ip| (candidate_ip_rank(*ip, default), u32::from(*ip)));
    addresses.dedup();
    Ok(addresses)
}

fn candidate_ip_rank(ip: Ipv4Addr, default: Option<Ipv4Addr>) -> u8 {
    if ip.is_loopback() {
        0
    } else if ip.is_private() {
        // LAN before overlay, even when the default route is Tailscale.
        1
    } else if Some(ip) == default {
        2
    } else if is_cgnat(ip) {
        3
    } else {
        4
    }
}

const fn is_cgnat(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 100 && octets[1] >= 64 && octets[1] <= 127
}

#[cfg(unix)]
fn interface_ipv4s() -> Vec<Ipv4Addr> {
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return Vec::new();
    }
    struct FreeIfAddrs(*mut libc::ifaddrs);
    impl Drop for FreeIfAddrs {
        fn drop(&mut self) {
            unsafe { libc::freeifaddrs(self.0) };
        }
    }
    let _guard = FreeIfAddrs(head);
    let mut out = Vec::new();
    let mut current = head;
    while !current.is_null() {
        let interface = unsafe { &*current };
        let address = interface.ifa_addr;
        if !address.is_null()
            && i32::from(unsafe { (*address).sa_family }) == libc::AF_INET
            && interface.ifa_flags & u32::try_from(libc::IFF_UP).unwrap_or(0) != 0
        {
            let socket = unsafe { &*(address.cast::<libc::sockaddr_in>()) };
            let ip = Ipv4Addr::from(u32::from_be(socket.sin_addr.s_addr));
            if !ip.is_unspecified() && !ip.is_multicast() && !ip.is_link_local() {
                out.push(ip);
            }
        }
        current = interface.ifa_next;
    }
    out
}

#[cfg(not(unix))]
fn interface_ipv4s() -> Vec<Ipv4Addr> {
    Vec::new()
}

/// No frame for this long: the encoder would not emit a forced IDR until
/// the screen changes, so a cached keyframe has to answer instead.
const STATIC_SCREEN_AFTER: Duration = Duration::from_millis(150);

/// The session's side of keyframe recovery: [`KeyframeGate`] plus what it
/// needs to know about the stream, and whether a viewer's send task is
/// still holding deltas back for a keyframe the gate deferred.
#[derive(Default)]
struct KeyframePolicy {
    gate: KeyframeGate,
    break_pending: bool,
    last_frame_at: Option<Duration>,
    rtt: Option<Duration>,
}

impl KeyframePolicy {
    fn screen_static(&self, now: Duration) -> bool {
        self.last_frame_at
            .is_none_or(|at| now.saturating_sub(at) >= STATIC_SCREEN_AFTER)
    }

    fn on_frame(&mut self, now: Duration, keyframe: bool) {
        self.last_frame_at = Some(now);
        if keyframe {
            self.gate.on_keyframe(now);
            self.break_pending = false;
        }
    }

    /// `local`: a send task broke a chain rather than a viewer asking.
    fn request(&mut self, now: Duration, local: bool, can_replay: bool) -> KeyframeAction {
        let action = if local {
            self.break_pending = true;
            self.gate.on_chain_break(now, can_replay)
        } else {
            self.gate.on_request(now, self.rtt, can_replay)
        };
        if action == KeyframeAction::Replay {
            self.break_pending = false;
        }
        action
    }

    /// Asks again for a break the gate deferred: its viewer sees no gap
    /// while deltas are held back, so it will not ask itself.
    fn retry(&mut self, now: Duration, can_replay: bool) -> KeyframeAction {
        if self.break_pending {
            self.request(now, true, can_replay)
        } else {
            KeyframeAction::Ignore
        }
    }

    /// A restarted capture: its first frame is a keyframe anyway.
    fn reset(&mut self) {
        self.gate.reset();
        self.break_pending = false;
        self.last_frame_at = None;
    }
}

/// Carries out what [`KeyframePolicy`] decided.
fn answer_keyframe_request(
    action: KeyframeAction,
    capture: &RemoteDesktopCapture,
    single_viewer: bool,
    latest_keyframe: &mut Option<EncodedVideoFrame>,
    wire_frames: &mut WireFrameSequence,
    frame_slot: &watch::Sender<Option<EncodedVideoFrame>>,
    suppress_deltas_until_keyframe: &mut bool,
) {
    match action {
        KeyframeAction::Ignore => return,
        // With multiple viewers, deltas still serve the healthy ones.
        KeyframeAction::Force => *suppress_deltas_until_keyframe |= single_viewer,
        KeyframeAction::Replay => {
            *suppress_deltas_until_keyframe = true;
            if let Some(mut keyframe) = latest_keyframe.clone() {
                keyframe.frame_id = wire_frames.replay_id();
                *latest_keyframe = Some(keyframe.clone());
                frame_slot.send_replace(Some(keyframe));
            }
        }
    }
    let _ = capture.force_keyframe();
}

#[expect(clippy::too_many_arguments)]
fn spawn_session(
    mut capture: RemoteDesktopCapture,
    mut stream: zeron_capture::CaptureStream,
    listener: TcpListener,
    quic_endpoint: Option<quinn::Endpoint>,
    relay: Option<(String, Arc<dyn zeron_rpc::TokenSource>)>,
    token: String,
    fans: broadcast::Sender<FanEvent>,
    frame_slot: watch::Sender<Option<EncodedVideoFrame>>,
    pixel_slot: watch::Sender<Option<PixelFrame>>,
    mut quality: QualityLadder,
    mut input_ctx: Option<InputContext>,
    mut virtual_screen: Option<VirtualScreen>,
    shared_config: Arc<StdMutex<Option<VideoConfig>>>,
    mut stop: mpsc::Receiver<()>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut raw_pixels = stream.pixel_frames();
        let mut raw_pixels_open = true;
        // Capture-stage gaps carry dependency information, but each restarted
        // pipeline begins at zero. Offset each generation into one monotonic
        // session-global wire sequence while preserving its local gaps.
        let mut wire_frames = WireFrameSequence::default();
        let mut latest_keyframe: Option<EncodedVideoFrame> = None;
        let mut suppress_deltas_until_keyframe = false;
        let mut latest_config: Option<VideoConfig> = None;
        let mut latest_cursor: Option<(u32, u32, bool)> = None;
        let (signal_tx, mut signal_rx) = mpsc::channel::<ViewerSignal>(64);
        let mut quic_endpoint = quic_endpoint;
        let mut abr = AbrController::new(quality.current().bitrate, quality.abr_settings());
        if abr.current_bps() != quality.current().bitrate
            && let Err(err) = capture.set_bitrate(abr.current_bps())
        {
            tracing::debug!(error = %err, "abr startup bitrate failed");
        }
        let mut keyframes = KeyframePolicy::default();
        let started_at = Instant::now();
        let mut abr_tick = tokio::time::interval(Duration::from_secs(1));
        abr_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut viewers = HashMap::<String, ViewerFeedbackState>::new();
        let mut aggregate_report_id = 0_u64;
        let mut unwatched = Unwatched::default();
        let relay_stop = tokio_util::sync::CancellationToken::new();
        if let Some((url, tokens)) = relay {
            tokio::spawn(relay::run_host(HostRelay {
                url,
                tokens,
                token: token.clone(),
                fans: fans.subscribe(),
                frames: frame_slot.subscribe(),
                config: shared_config.clone(),
                signals: signal_tx.clone(),
                stop: relay_stop.clone(),
            }));
        }
        loop {
            tokio::select! {
                _ = stop.recv() => break,
                accept = listener.accept() => {
                    match accept {
                        Ok((_, peer)) if !media::tcp_fallback_allowed(peer.ip()) => {
                            tracing::debug!(%peer, "plaintext screen viewer refused off private networks");
                        }
                        Ok((sock, _)) => {
                            // A new viewer decodes nothing until the next IDR;
                            // don't make it wait out the keyframe interval.
                            let _ = capture.force_keyframe();
                            let token = token.clone();
                            let fans = fans.subscribe();
                            let frames = frame_slot.subscribe();
                            let config = latest_config.clone();
                            let keyframe = latest_keyframe.clone();
                            let signals = signal_tx.clone();
                            tokio::spawn(serve_viewer(
                                sock, token, config, keyframe, fans, frames, signals,
                            ));
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "screen listen accept failed");
                        }
                    }
                }
                incoming = accept_quic(quic_endpoint.as_ref()) => {
                    match incoming {
                        Some(incoming) => {
                            let _ = capture.force_keyframe();
                            let token = token.clone();
                            let fans = fans.subscribe();
                            let frames = frame_slot.subscribe();
                            let config = latest_config.clone();
                            let cursor = latest_cursor;
                            let signals = signal_tx.clone();
                            tokio::spawn(serve_quic_viewer(
                                incoming, token, config, cursor, fans, frames, signals,
                            ));
                        }
                        None => quic_endpoint = None,
                    }
                }
                signal = signal_rx.recv() => {
                    match signal {
                        Some(ViewerSignal::Connected { viewer_id, feedback_capable }) => {
                            viewers.insert(viewer_id, ViewerFeedbackState {
                                feedback_capable,
                                last_seen: started_at.elapsed(),
                                last_report_id: None,
                                pending: None,
                            });
                        }
                        Some(ViewerSignal::Input { batch, reset_before }) => {
                            match input_ctx.as_mut() {
                                Some(ctx) => {
                                    if reset_before {
                                        ctx.release_all();
                                    }
                                    ctx.apply(&batch);
                                }
                                None => tracing::trace!(
                                    sequence = batch.sequence,
                                    "viewer input ignored: session does not accept control",
                                ),
                            }
                        }
                        Some(ViewerSignal::Feedback { viewer_id, feedback }) => {
                            let state = viewers.entry(viewer_id).or_insert(ViewerFeedbackState {
                                feedback_capable: true,
                                last_seen: started_at.elapsed(),
                                last_report_id: None,
                                pending: None,
                            });
                            let fresh = feedback.report_id == 0
                                || state.last_report_id.is_none_or(
                                    |previous| feedback.report_id > previous
                                );
                            if fresh {
                                if feedback.report_id != 0 {
                                    state.last_report_id = Some(feedback.report_id);
                                }
                                state.last_seen = started_at.elapsed();
                                state.pending = Some(feedback);
                            }
                        }
                        Some(ViewerSignal::FrameSent { keyframe, dropped_fragments }) => {
                            abr.record_frame_send(keyframe, dropped_fragments);
                        }
                        Some(ViewerSignal::Disconnected { viewer_id }) => {
                            viewers.remove(&viewer_id);
                            if let Some(ctx) = input_ctx.as_mut() {
                                ctx.release_all();
                            }
                        }
                        Some(
                            signal @ (ViewerSignal::KeyframeRequest
                            | ViewerSignal::ChainBroken { .. }),
                        ) => {
                            let local = match signal {
                                ViewerSignal::ChainBroken { skipped } => {
                                    abr.record_skipped_frames(skipped);
                                    true
                                }
                                _ => false,
                            };
                            let now = started_at.elapsed();
                            // A cached replay is safe for the common one-viewer
                            // session. With multiple viewers it would rewind
                            // healthy peers too, so only force a fresh IDR.
                            let can_replay = viewers.len() <= 1
                                && latest_keyframe.is_some()
                                && keyframes.screen_static(now);
                            let action = keyframes.request(now, local, can_replay);
                            answer_keyframe_request(
                                action,
                                &capture,
                                viewers.len() <= 1,
                                &mut latest_keyframe,
                                &mut wire_frames,
                                &frame_slot,
                                &mut suppress_deltas_until_keyframe,
                            );
                        }
                        None => {}
                    }
                }
                _ = abr_tick.tick() => {
                    let now = started_at.elapsed();
                    let watched = !viewers.is_empty() || has_local_viewer(&pixel_slot);
                    if unwatched.expired(watched, now) {
                        tracing::info!("screen session ended: no viewers");
                        break;
                    }
                    let capture_drops = capture.take_dropped_frames();
                    if !viewers.is_empty() {
                        abr.record_capture_drops(capture_drops);
                    }
                    let report = aggregate_feedback(&mut viewers, aggregate_report_id, now);
                    if let Some(rtt) = report.as_ref().and_then(|report| report.rtt_micros) {
                        keyframes.rtt = Some(Duration::from_micros(u64::from(rtt)));
                    }
                    let can_replay = viewers.len() <= 1
                        && latest_keyframe.is_some()
                        && keyframes.screen_static(now);
                    let action = keyframes.retry(now, can_replay);
                    answer_keyframe_request(
                        action,
                        &capture,
                        viewers.len() <= 1,
                        &mut latest_keyframe,
                        &mut wire_frames,
                        &frame_slot,
                        &mut suppress_deltas_until_keyframe,
                    );
                    let next_tier = report.as_ref().and_then(|report| {
                        quality.observe(report, abr.current_bps(), capture_drops, now)
                    });
                    let update = report
                        .as_ref()
                        .and_then(|report| abr.on_feedback(report, now))
                        .or_else(|| {
                            if viewers.is_empty() {
                                None
                            } else {
                                abr.on_tick(now)
                            }
                        });
                    aggregate_report_id = aggregate_report_id.saturating_add(1);

                    let mut reconfigured = false;
                    if let Some((tier, cause)) = next_tier {
                        let mut next = quality.tiers[tier].clone();
                        next.bitrate = transition_bitrate(
                            cause == TierChange::NetworkPressure,
                            abr.current_bps(),
                            next.bitrate,
                        );
                        match RemoteDesktopCapture::start(next.clone()).await {
                            Ok((next_capture, next_stream)) => {
                                let mut old_capture = std::mem::replace(&mut capture, next_capture);
                                stream = next_stream;
                                raw_pixels = stream.pixel_frames();
                                raw_pixels_open = true;
                                wire_frames.begin_generation();
                                latest_keyframe = None;
                                suppress_deltas_until_keyframe = true;
                                latest_config = None;
                                latest_cursor = None;
                                forget_stream(&frame_slot, &pixel_slot, &shared_config);
                                quality.commit(tier, now);
                                abr = AbrController::resume(next.bitrate, quality.abr_settings());
                                keyframes.reset();
                                let _ = capture.force_keyframe();
                                let _ = old_capture.stop().await;
                                tracing::info!(
                                    width = next.width,
                                    height = next.height,
                                    fps = next.fps,
                                    bitrate = next.bitrate,
                                    cause = ?cause,
                                    "screen quality tier changed",
                                );
                                reconfigured = true;
                            }
                            Err(err) => {
                                tracing::warn!(error = %err, "screen quality change failed");
                            }
                        }
                    }
                    if !reconfigured && let Some(update) = update {
                        apply_bitrate_update(&capture, update);
                    }
                }
                event = stream.recv() => {
                    match event {
                        Some(CaptureEvent::VideoConfig(config)) => {
                            latest_config = Some(config.clone());
                            if let Ok(mut slot) = shared_config.lock() {
                                *slot = Some(config.clone());
                            }
                            let _ = fans.send(FanEvent::Config(config));
                        }
                        Some(CaptureEvent::Frame(mut frame)) => {
                            frame.frame_id = wire_frames.map(frame.frame_id);
                            let now = started_at.elapsed();
                            keyframes.on_frame(now, frame.keyframe);
                            if suppress_deltas_until_keyframe && !frame.keyframe {
                                continue;
                            }
                            if frame.keyframe {
                                suppress_deltas_until_keyframe = false;
                                latest_keyframe = Some(frame.clone());
                            }
                            frame_slot.send_replace(Some(frame));
                            // The screen just changed, so a deferred break
                            // can only be answered by a fresh IDR.
                            let action = keyframes.retry(now, false);
                            answer_keyframe_request(
                                action,
                                &capture,
                                viewers.len() <= 1,
                                &mut latest_keyframe,
                                &mut wire_frames,
                                &frame_slot,
                                &mut suppress_deltas_until_keyframe,
                            );
                        }
                        Some(CaptureEvent::Error(err)) => {
                            tracing::warn!(error = %err, "screen capture error");
                            let _ = fans.send(FanEvent::Stopped);
                            break;
                        }
                        Some(CaptureEvent::Stopped) | None => {
                            let _ = fans.send(FanEvent::Stopped);
                            break;
                        }
                        Some(CaptureEvent::CursorPosition { x, y, visible }) => {
                            latest_cursor = Some((x, y, visible));
                            let _ = fans.send(FanEvent::CursorPosition { x, y, visible });
                        }
                    }
                }
                changed = raw_pixels.changed(), if raw_pixels_open => {
                    if changed.is_err() {
                        raw_pixels_open = false;
                    } else {
                        pixel_slot.send_replace(raw_pixels.borrow_and_update().clone());
                    }
                }
                spec = wanted_spec_changed(virtual_screen.as_mut()) => {
                    // The viewer's view changed shape. The display cannot be
                    // resized, so this is a new display and a new capture of
                    // it; the session, its viewers and its token carry on, and
                    // the picture resumes on the first keyframe.
                    let Some(screen) = virtual_screen.as_mut() else {
                        continue;
                    };
                    // Nothing may stay pressed on a display that is going away.
                    if let Some(ctx) = input_ctx.as_mut() {
                        ctx.release_all();
                    }
                    let _ = capture.stop().await;
                    let shows_cursor = quality.current().shows_cursor;
                    let restarted = async {
                        screen.replace(spec).await?;
                        let ladder =
                            QualityLadder::share_virtual(screen.display_id(), spec, shows_cursor);
                        let started = RemoteDesktopCapture::start(ladder.current().clone()).await?;
                        Ok::<_, CaptureError>((ladder, started))
                    }
                    .await;
                    match restarted {
                        Ok((ladder, (next_capture, next_stream))) => {
                            capture = next_capture;
                            stream = next_stream;
                            raw_pixels = stream.pixel_frames();
                            raw_pixels_open = true;
                            wire_frames.begin_generation();
                            latest_keyframe = None;
                            suppress_deltas_until_keyframe = true;
                            latest_config = None;
                            latest_cursor = None;
                            forget_stream(&frame_slot, &pixel_slot, &shared_config);
                            quality = ladder;
                            abr = AbrController::resume(
                                quality.current().bitrate,
                                quality.abr_settings(),
                            );
                            keyframes.reset();
                            let _ = capture.force_keyframe();
                            let display_id = Some(screen.display_id());
                            if let Some(ctx) = input_ctx.as_mut()
                                && let Ok(bounds) = zeron_capture::display_point_bounds(display_id)
                            {
                                ctx.bounds = bounds;
                            }
                            tracing::info!(
                                width = spec.width,
                                height = spec.height,
                                "screen share display resized",
                            );
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "screen share display resize failed");
                            let _ = fans.send(FanEvent::Stopped);
                            break;
                        }
                    }
                }
            }
        }
        // Before the teardown awaits: the hub must not hand out this session.
        stop.close();
        relay_stop.cancel();
        if let Some(endpoint) = quic_endpoint {
            endpoint.close(0u32.into(), b"session over");
        }
        if let Some(ctx) = input_ctx.as_mut() {
            ctx.release_all();
        }
        let _ = capture.stop().await;
        // After the capture: nothing is left reading a display that is gone.
        if let Some(screen) = virtual_screen {
            screen.remove().await;
        }
        let _ = fans.send(FanEvent::Stopped);
    })
}

/// A restarted capture is a new stream: nothing cached from the old one may
/// reach a viewer, in this process or another.
fn forget_stream(
    frame_slot: &watch::Sender<Option<EncodedVideoFrame>>,
    pixel_slot: &watch::Sender<Option<PixelFrame>>,
    shared_config: &StdMutex<Option<VideoConfig>>,
) {
    frame_slot.send_replace(None);
    pixel_slot.send_replace(None);
    if let Ok(mut slot) = shared_config.lock() {
        *slot = None;
    }
}

fn aggregate_feedback(
    viewers: &mut HashMap<String, ViewerFeedbackState>,
    report_id: u64,
    now: Duration,
) -> Option<Feedback> {
    let feedback_capable = viewers
        .values()
        .filter(|viewer| viewer.feedback_capable)
        .count();
    let reporting = viewers
        .values()
        .filter(|viewer| viewer.feedback_capable && viewer.pending.is_some())
        .count();
    let has_legacy_viewer = viewers.values().any(|viewer| !viewer.feedback_capable);
    let stale_viewer = viewers.values().any(|viewer| {
        viewer.feedback_capable && now.saturating_sub(viewer.last_seen) >= Duration::from_secs(3)
    });
    let mut worst = viewers
        .values_mut()
        .filter_map(|viewer| viewer.pending.take())
        .max_by_key(feedback_pressure_score);

    if worst.is_none() && stale_viewer {
        worst = Some(Feedback {
            interval_millis: 1000,
            inflight_frames: 1,
            queue_dropped: 5,
            ..Feedback::default()
        });
    }
    let mut worst = worst?;
    // Missing/legacy reporters must veto promotion of the one shared encode.
    if reporting < feedback_capable || has_legacy_viewer {
        worst.stale_fragments = worst.stale_fragments.max(1);
    }
    if stale_viewer {
        worst.queue_dropped = worst.queue_dropped.max(5);
    }
    worst.report_id = report_id;
    Some(worst)
}

fn feedback_pressure_score(feedback: &Feedback) -> (u8, u64, u32, u64, u32, u32, u32) {
    let total =
        u64::from(feedback.frames_complete).saturating_add(u64::from(feedback.frames_dropped));
    let loss_ppm = u64::from(feedback.frames_dropped)
        .saturating_mul(1_000_000)
        .checked_div(total)
        .unwrap_or(0);
    let client_drops = u64::from(feedback.decode_dropped)
        .saturating_add(u64::from(feedback.render_dropped))
        .saturating_add(u64::from(feedback.queue_dropped));
    let severe_loss = feedback.frames_dropped >= 3 && loss_ppm >= 200_000;
    let moderate_loss = feedback.frames_dropped >= 2 && loss_ppm >= 80_000;
    let severity = if severe_loss
        || client_drops >= 5
        || feedback.decode_latency_micros >= 250_000
        || feedback.rtt_micros.is_some_and(|rtt| rtt >= 500_000)
    {
        3
    } else if moderate_loss
        || client_drops >= 2
        || feedback.decode_latency_micros >= 100_000
        || feedback.rtt_micros.is_some_and(|rtt| rtt >= 250_000)
        || (feedback.inflight_frames > 0 && feedback.frames_complete == 0)
    {
        2
    } else if feedback.frames_dropped > 0 || feedback.stale_fragments > 0 {
        1
    } else {
        0
    };
    (
        severity,
        loss_ppm,
        feedback.decode_latency_micros,
        client_drops,
        feedback.inflight_frames,
        feedback.rtt_micros.unwrap_or(0),
        u32::MAX.saturating_sub(feedback.frames_complete),
    )
}

/// The bitrate a freshly started tier begins at. A network-limited downshift
/// keeps the congested rate (the link, not the tier, is the limit); every
/// other change starts at the tier's nominal rate, since a capture- or
/// viewer-limited downshift was never about bits.
fn transition_bitrate(network_limited: bool, current_bps: u32, nominal_bps: u32) -> u32 {
    if network_limited {
        current_bps.min(nominal_bps)
    } else {
        nominal_bps
    }
}

fn apply_bitrate_update(capture: &RemoteDesktopCapture, update: BitrateUpdate) {
    tracing::debug!(
        bps = update.bps,
        previous_bps = update.previous_bps,
        reason = update.reason.as_str(),
        complete = update.signals.completed_frames,
        dropped = update.signals.dropped_frames,
        decode_dropped = update.signals.decode_dropped,
        render_dropped = update.signals.render_dropped,
        "abr retuned encoder bitrate",
    );
    if let Err(err) = capture.set_bitrate(update.bps) {
        tracing::debug!(error = %err, "abr bitrate update failed");
    }
}

/// `None` endpoint (QUIC unavailable or closed) never resolves, so the
/// session select simply stops taking that arm.
async fn accept_quic(endpoint: Option<&quinn::Endpoint>) -> Option<quinn::Incoming> {
    match endpoint {
        Some(endpoint) => endpoint.accept().await,
        None => std::future::pending().await,
    }
}

async fn serve_quic_viewer(
    incoming: quinn::Incoming,
    token: String,
    latest_config: Option<VideoConfig>,
    latest_cursor: Option<(u32, u32, bool)>,
    mut fans: broadcast::Receiver<FanEvent>,
    mut frames: watch::Receiver<Option<EncodedVideoFrame>>,
    signals: mpsc::Sender<ViewerSignal>,
) {
    let viewer_id = crate::new_id();
    let connection = match incoming.await {
        Ok(connection) => connection,
        Err(err) => {
            tracing::debug!(error = %err, "screen quic accept failed");
            return;
        }
    };
    // The viewer opens the control stream and speaks first (magic + token).
    let (mut send, mut recv) = match connection.accept_bi().await {
        Ok(pair) => pair,
        Err(err) => {
            tracing::debug!(error = %err, "screen quic control stream failed");
            return;
        }
    };
    let presented = match media::read_handshake(&mut recv).await {
        Ok(presented) => presented,
        Err(err) => {
            tracing::debug!(error = %err, "screen quic handshake failed");
            return;
        }
    };
    if presented != token {
        let _ = quic::write_control(&mut send, &ControlMessage::Error("unauthorized".into())).await;
        return;
    }
    let mut config_ack_deadline = None;
    if let Some(config) = latest_config {
        let message = ControlMessage::Config(quic::wire_config(&config));
        if quic::write_control(&mut send, &message).await.is_err() {
            return;
        }
        config_ack_deadline = Some(tokio::time::Instant::now() + Duration::from_millis(100));
    }
    if let Some((x, y, visible)) = latest_cursor {
        // Best effort like every later cursor sample: the next 60 Hz update
        // replaces a lost one, and old viewers ignore the unknown tag.
        let _ =
            connection.send_datagram(Datagram::CursorPosition { x, y, visible }.encode().into());
    }
    let _ = signals
        .send(ViewerSignal::Connected {
            viewer_id: viewer_id.clone(),
            feedback_capable: true,
        })
        .await;
    // Control reads get their own task: `read_control` is not
    // cancellation-safe, so it must never sit in a select arm.
    let control_signals = signals.clone();
    let control_reader = tokio::spawn(async move {
        while let Ok(message) = quic::read_control(&mut recv).await {
            if matches!(message, ControlMessage::KeyframeRequest) {
                let _ = control_signals.send(ViewerSignal::KeyframeRequest).await;
            }
        }
    });

    let mut chain = DeltaChain::new();
    let mut last_input_sequence: u64 = 0;
    let mut gated_frame: Option<EncodedVideoFrame> = None;
    let mut unacked_keyframe: Option<(EncodedVideoFrame, u32)> = None;
    let mut exact_keyframe_ack = false;
    // Reset whenever a keyframe is armed: the arm sits disabled between
    // keyframes, so an un-reset interval is already overdue and would resend
    // the whole keyframe before the viewer's ack could arrive.
    let mut keyframe_retry = tokio::time::interval(Duration::from_millis(250));
    keyframe_retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            event = fans.recv() => match event {
                Ok(FanEvent::Config(config)) => {
                    let message = ControlMessage::Config(quic::wire_config(&config));
                    if quic::write_control(&mut send, &message).await.is_err() {
                        break;
                    }
                    config_ack_deadline =
                        Some(tokio::time::Instant::now() + Duration::from_millis(100));
                    gated_frame = None;
                    unacked_keyframe = None;
                }
                Ok(FanEvent::CursorPosition { x, y, visible }) => {
                    // Latest-wins datagram, never the ordered control stream:
                    // a 60 Hz pointer must not queue behind a keyframe, and a
                    // dropped sample is superseded by the next one.
                    if let Err(quinn::SendDatagramError::ConnectionLost(_)) = connection
                        .send_datagram(Datagram::CursorPosition { x, y, visible }.encode().into())
                    {
                        break;
                    }
                }
                Ok(FanEvent::Stopped) => {
                    let _ = quic::write_control(&mut send, &ControlMessage::Goodbye).await;
                    break;
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break,
            },
            _ = wait_for_config_ack(config_ack_deadline), if config_ack_deadline.is_some() => {
                config_ack_deadline = None;
                if let Some(frame) = gated_frame.take() {
                    match offer_frame(&connection, &mut chain, &frame, &signals).await {
                        Err(()) => break,
                        Ok(true) if frame.keyframe => {
                            unacked_keyframe = Some((frame, 0));
                            keyframe_retry.reset();
                        }
                        Ok(_) => {}
                    }
                }
                let _ = signals.send(ViewerSignal::KeyframeRequest).await;
            }
            _ = keyframe_retry.tick(),
                if config_ack_deadline.is_none() && unacked_keyframe.is_some() => {
                let retry = unacked_keyframe.as_mut().and_then(|(frame, attempts)| {
                    let should_send = *attempts < 20 || (*attempts).is_multiple_of(4);
                    *attempts = attempts.saturating_add(1);
                    if should_send {
                        Some(frame.clone())
                    } else {
                        None
                    }
                });
                if let Some(frame) = retry
                    && transmit_frame(&connection, &frame, &signals).await.is_err()
                {
                    break;
                }
            }
            changed = frames.changed() => {
                if changed.is_err() {
                    break;
                }
                let frame = frames.borrow_and_update().clone();
                if let Some(frame) = frame {
                    if config_ack_deadline.is_some() {
                        if gated_frame.as_ref().is_none_or(|held| !held.keyframe || frame.keyframe) {
                            gated_frame = Some(frame);
                        }
                    } else {
                        match offer_frame(&connection, &mut chain, &frame, &signals).await {
                            Err(()) => break,
                            Ok(true) if frame.keyframe => {
                                unacked_keyframe = Some((frame, 0));
                                keyframe_retry.reset();
                            }
                            Ok(_) => {}
                        }
                    }
                }
            }
            datagram = connection.read_datagram() => match datagram {
                Ok(bytes) => {
                    let was_waiting_for_config = config_ack_deadline.is_some();
                    forward_viewer_datagram(
                        &bytes,
                        &connection,
                        &viewer_id,
                        &signals,
                        &mut last_input_sequence,
                        &mut config_ack_deadline,
                        &mut unacked_keyframe,
                        &mut exact_keyframe_ack,
                    ).await;
                    if was_waiting_for_config
                        && config_ack_deadline.is_none()
                        && let Some(frame) = gated_frame.take()
                    {
                        match offer_frame(&connection, &mut chain, &frame, &signals).await {
                            Err(()) => break,
                            Ok(true) if frame.keyframe => {
                                unacked_keyframe = Some((frame, 0));
                                keyframe_retry.reset();
                            }
                            Ok(_) => {}
                        }
                    }
                }
                Err(_) => break,
            },
        }
    }
    control_reader.abort();
    let _ = signals.send(ViewerSignal::Disconnected { viewer_id }).await;
    connection.close(0u32.into(), b"done");
}

/// Sends `frame` if this viewer's decoder can use it. `Ok(sent)`; `Err` once
/// the connection is gone.
async fn offer_frame(
    connection: &quinn::Connection,
    chain: &mut DeltaChain,
    frame: &EncodedVideoFrame,
    signals: &mpsc::Sender<ViewerSignal>,
) -> Result<bool, ()> {
    match chain.admit(frame.frame_id, frame.keyframe) {
        ChainStep::Send => {
            if transmit_frame(connection, frame, signals).await? > 0 && !frame.keyframe {
                chain.mark_broken();
                let _ = signals.try_send(ViewerSignal::ChainBroken { skipped: 0 });
            }
            Ok(true)
        }
        ChainStep::Skip { broke } => {
            // Every held frame, not just the one that broke the chain: the
            // viewer sees no gap and will not ask for the keyframe itself.
            let skipped = broke.unwrap_or(0);
            let _ = signals.try_send(ViewerSignal::ChainBroken { skipped });
            Ok(false)
        }
    }
}

/// Returns how many fragments never made it into the send buffer.
async fn transmit_frame(
    connection: &quinn::Connection,
    frame: &EncodedVideoFrame,
    signals: &mpsc::Sender<ViewerSignal>,
) -> Result<usize, ()> {
    let mut dropped_fragments = send_frame_datagrams(connection, frame).await?;
    if frame.keyframe && dropped_fragments > 0 {
        // Retry the same frame id: the reassembler accepts duplicate
        // fragments and fills whichever pieces were lost during the first
        // burst. This also recovers a fully dropped IDR on a static screen.
        tokio::time::sleep(Duration::from_millis(15)).await;
        dropped_fragments = send_frame_datagrams(connection, frame).await?;
        if dropped_fragments > 0 {
            let _ = signals.send(ViewerSignal::ChainBroken { skipped: 0 }).await;
        }
    }
    let _ = signals.try_send(ViewerSignal::FrameSent {
        keyframe: frame.keyframe,
        dropped_fragments,
    });
    Ok(dropped_fragments)
}

async fn wait_for_config_ack(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

/// How long a frame may wait for room in the datagram send buffer. Waiting
/// (rather than `send_datagram`, which evicts older fragments) keeps the
/// IDR's tail and the deltas right behind it, which would otherwise cost
/// another IDR. A delta gets less patience: the send task reads no viewer
/// input meanwhile, and past this the link is not keeping up anyway.
const KEYFRAME_SEND_DEADLINE: Duration = Duration::from_millis(1_200);
const DELTA_SEND_DEADLINE: Duration = Duration::from_millis(100);

async fn send_frame_datagrams(
    connection: &quinn::Connection,
    frame: &EncodedVideoFrame,
) -> Result<usize, ()> {
    // Re-read per frame: the limit grows once path MTU discovery succeeds.
    let fragmenter = Fragmenter::new(datagram_budget(connection.max_datagram_size()));
    let mut encoded = Vec::new();
    let layout = match fragmenter.encode_frame_into(
        frame.frame_id,
        frame.pts_micros,
        frame.keyframe,
        &frame.data,
        &mut encoded,
    ) {
        Ok(layout) => layout,
        Err(err) => {
            tracing::debug!(error = %err, "screen frame not fragmentable");
            return Ok(0);
        }
    };
    let encoded = bytes::Bytes::from(encoded);
    let patience = if frame.keyframe {
        KEYFRAME_SEND_DEADLINE
    } else {
        DELTA_SEND_DEADLINE
    };
    let deadline = Instant::now() + patience;
    for (index, range) in layout.ranges().enumerate() {
        let unsent = layout.len() - index;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(unsent);
        }
        match tokio::time::timeout(remaining, connection.send_datagram_wait(encoded.slice(range)))
            .await
        {
            Ok(Ok(())) => {}
            Ok(Err(quinn::SendDatagramError::ConnectionLost(_))) => return Err(()),
            Ok(Err(err)) => {
                tracing::debug!(error = %err, "screen datagram dropped");
                return Ok(unsent);
            }
            Err(_) => return Ok(unsent),
        }
    }
    Ok(0)
}

#[expect(clippy::too_many_arguments)]
async fn forward_viewer_datagram(
    bytes: &[u8],
    connection: &quinn::Connection,
    viewer_id: &str,
    signals: &mpsc::Sender<ViewerSignal>,
    last_input_sequence: &mut u64,
    config_ack_deadline: &mut Option<tokio::time::Instant>,
    unacked_keyframe: &mut Option<(EncodedVideoFrame, u32)>,
    exact_keyframe_ack: &mut bool,
) {
    match Datagram::decode(bytes) {
        Ok(Datagram::Input(batch)) => {
            // Ack duplicates too: a release is retried until the viewer knows
            // this sequence (or a later one) reached the host.
            let _ = connection.send_datagram(Datagram::InputAck(batch.sequence).encode().into());
            // Datagrams duplicate and reorder; a batch at or below the last
            // applied sequence would replay input, so it is dropped here,
            // per connection, before it reaches the injector.
            if batch.sequence <= *last_input_sequence {
                tracing::trace!(
                    sequence = batch.sequence,
                    latest = *last_input_sequence,
                    "stale input batch dropped",
                );
                return;
            }
            let reset_before = *last_input_sequence != 0
                && batch.sequence > (*last_input_sequence).saturating_add(1);
            *last_input_sequence = batch.sequence;
            let _ = signals
                .send(ViewerSignal::Input {
                    batch,
                    reset_before,
                })
                .await;
        }
        Ok(Datagram::Feedback(feedback)) => {
            if !*exact_keyframe_ack && feedback.keyframes_seen > 0 {
                *unacked_keyframe = None;
            }
            let _ = signals
                .send(ViewerSignal::Feedback {
                    viewer_id: viewer_id.to_string(),
                    feedback,
                })
                .await;
        }
        Ok(Datagram::Ping(nonce)) => {
            let _ = connection.send_datagram(Datagram::Pong(nonce).encode().into());
        }
        Ok(Datagram::ConfigAck) => {
            *exact_keyframe_ack = true;
            if config_ack_deadline.take().is_some() {
                let _ = signals.send(ViewerSignal::KeyframeRequest).await;
            }
        }
        Ok(Datagram::KeyframeAck(frame_id)) => {
            *exact_keyframe_ack = true;
            if unacked_keyframe
                .as_ref()
                .is_some_and(|(frame, _)| frame.frame_id == frame_id)
            {
                *unacked_keyframe = None;
            }
        }
        Ok(
            Datagram::Video(_)
            | Datagram::Pong(_)
            | Datagram::InputAck(_)
            | Datagram::CursorPosition { .. },
        ) => {}
        Err(err) => {
            tracing::debug!(error = %err, "bad viewer datagram");
        }
    }
}

async fn serve_viewer(
    mut sock: TcpStream,
    token: String,
    latest_config: Option<VideoConfig>,
    initial_keyframe: Option<EncodedVideoFrame>,
    mut fans: broadcast::Receiver<FanEvent>,
    mut frames: watch::Receiver<Option<EncodedVideoFrame>>,
    signals: mpsc::Sender<ViewerSignal>,
) {
    let viewer_id = crate::new_id();
    let presented = match media::read_handshake(&mut sock).await {
        Ok(presented) => presented,
        Err(err) => {
            tracing::debug!(error = %err, "screen handshake failed");
            return;
        }
    };
    if presented != token {
        let _ = media::write_message(&mut sock, &MediaMessage::Error("unauthorized".into())).await;
        return;
    }
    if let Some(config) = latest_config
        && media::write_message(&mut sock, &MediaMessage::Config(config))
            .await
            .is_err()
    {
        return;
    }
    if let Some(keyframe) = initial_keyframe
        && media::write_message(&mut sock, &MediaMessage::Frame(keyframe))
            .await
            .is_err()
    {
        return;
    }
    let (mut read, mut write) = sock.into_split();
    let control_signals = signals.clone();
    let control_reader = tokio::spawn(async move {
        while let Ok(message) = quic::read_control(&mut read).await {
            if matches!(message, ControlMessage::KeyframeRequest) {
                let _ = control_signals.send(ViewerSignal::KeyframeRequest).await;
            }
        }
    });
    let _ = signals
        .send(ViewerSignal::Connected {
            viewer_id: viewer_id.clone(),
            feedback_capable: false,
        })
        .await;
    loop {
        tokio::select! {
            biased;
            event = fans.recv() => match event {
                Ok(FanEvent::Config(config)) => {
                    if media::write_message(&mut write, &MediaMessage::Config(config))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Ok(FanEvent::CursorPosition { .. }) => {
                    // Legacy TCP viewers cannot control the host and receive
                    // the system cursor baked into their video.
                }
                Ok(FanEvent::Stopped) => {
                    let _ = media::write_message(&mut write, &MediaMessage::Goodbye).await;
                    break;
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break,
            },
            changed = frames.changed() => {
                if changed.is_err() {
                    break;
                }
                // Clone out of the borrow before awaiting: a watch borrow held
                // across `.await` would block the capture task's send_replace.
                let frame = frames.borrow_and_update().clone();
                if let Some(frame) = frame
                    && media::write_message(&mut write, &MediaMessage::Frame(frame))
                        .await
                        .is_err()
                {
                    break;
                }
            }
        }
    }
    control_reader.abort();
    let _ = signals.send(ViewerSignal::Disconnected { viewer_id }).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeron_proto::screen::ScreenPermission;

    #[test]
    fn a_session_nobody_watches_ends_after_its_grace() {
        let secs = Duration::from_secs;
        // Never watched: the start grace, measured from the session's start.
        let mut never = Unwatched::default();
        assert!(!never.expired(false, secs(1)));
        assert!(!never.expired(false, UNWATCHED_START_GRACE - secs(1)));
        assert!(never.expired(false, UNWATCHED_START_GRACE));

        // Watched for as long as it likes, then the shorter grace from the
        // last tick that saw a viewer.
        let mut session = Unwatched::default();
        assert!(!session.expired(true, secs(2)));
        assert!(!session.expired(true, secs(600)));
        assert!(!session.expired(false, secs(601)));
        assert!(!session.expired(false, secs(600) + UNWATCHED_GRACE - secs(1)));
        // A viewer back inside the grace keeps it alive and restarts it.
        assert!(!session.expired(true, secs(608)));
        assert!(!session.expired(false, secs(617)));
        assert!(session.expired(false, secs(618)));
    }

    /// A session parked in the hub as `start` leaves it, with the worker's
    /// ends of its channels handed back in place of a capture loop.
    async fn park_session(
        hub: &ScreenHub,
        role: ScreenRole,
        session_id: &str,
    ) -> (mpsc::Receiver<()>, watch::Sender<Option<PixelFrame>>) {
        let (fans, _) = broadcast::channel(16);
        let (_frame_tx, frames) = watch::channel(None);
        let (pixel_tx, pixels) = watch::channel(None);
        let (stop, stop_rx) = mpsc::channel(1);
        *slot(&mut *hub.inner.lock().await, role) = Some(LiveSession {
            session_id: session_id.into(),
            token: "token".into(),
            role,
            offer_sdp: String::new(),
            latest_config: Arc::new(StdMutex::new(None)),
            fans,
            frames,
            pixels,
            virtual_display: None,
            stop,
            _worker: tokio::spawn(async {}),
        });
        (stop_rx, pixel_tx)
    }

    /// Gives a parked share a display of its own, as far as the hub can tell,
    /// and hands back the worker's view of the size it is asked for.
    async fn park_virtual_display(
        hub: &ScreenHub,
        spec: VirtualDisplaySpec,
        display_id: u32,
    ) -> watch::Receiver<VirtualDisplaySpec> {
        let (wanted, wanted_rx) = watch::channel(spec);
        let mut gate = hub.inner.lock().await;
        let live = gate.share.as_mut().expect("a parked share");
        live.virtual_display = Some(VirtualShare {
            wanted,
            display_id: Arc::new(AtomicU32::new(display_id)),
            fitted: false,
            staged: Arc::new(StdMutex::new(None)),
            stage_lock: Arc::new(Mutex::new(())),
        });
        wanted_rx
    }

    /// What a [`FakeDisplays`] was asked to do, in order.
    #[derive(Clone, Debug, PartialEq, Eq)]
    enum DisplayStep {
        Create(u32),
        Mirror { physical: u32, onto: u32 },
        Unmirror(u32),
        Remove(u32),
    }

    /// A window server with one monitor, [`FakeDisplays::MONITOR`], that
    /// records every step and can be told to refuse the next mirror.
    #[derive(Default)]
    struct FakeDisplays {
        steps: StdMutex<Vec<DisplayStep>>,
        next_id: AtomicU32,
        /// What the monitor mirrors right now.
        mirrored: StdMutex<Option<u32>>,
        refuse_mirror: AtomicBool,
    }

    impl FakeDisplays {
        const MONITOR: u32 = 1;

        fn steps(&self) -> Vec<DisplayStep> {
            self.steps.lock().unwrap().clone()
        }

        fn mirrored(&self) -> Option<u32> {
            *self.mirrored.lock().unwrap()
        }

        fn record(&self, step: DisplayStep) {
            self.steps.lock().unwrap().push(step);
        }
    }

    struct FakeDisplay {
        id: u32,
        displays: Arc<FakeDisplays>,
    }

    impl MadeDisplay for FakeDisplay {
        fn display_id(&self) -> u32 {
            self.id
        }
    }

    impl Drop for FakeDisplay {
        fn drop(&mut self) {
            self.displays.record(DisplayStep::Remove(self.id));
        }
    }

    /// The `Arc` the hub holds is a handle onto the shared fake.
    struct FakeHandle(Arc<FakeDisplays>);

    impl DisplaySystem for FakeHandle {
        fn create(&self, _spec: VirtualDisplaySpec) -> Result<Box<dyn MadeDisplay>, CaptureError> {
            let id = 100 + self.0.next_id.fetch_add(1, Ordering::AcqRel);
            self.0.record(DisplayStep::Create(id));
            Ok(Box::new(FakeDisplay {
                id,
                displays: self.0.clone(),
            }))
        }

        fn capturable(&self, _display_id: u32) -> bool {
            true
        }

        fn mirror_target(&self, requested: Option<u32>) -> Option<u32> {
            Some(requested.unwrap_or(FakeDisplays::MONITOR))
        }

        fn mirror(&self, physical: u32, onto: u32) -> Result<(), CaptureError> {
            self.0.record(DisplayStep::Mirror { physical, onto });
            // A configuration that half-applied before failing: the monitor
            // is left pointing at the display.
            *self.0.mirrored.lock().unwrap() = Some(onto);
            if self.0.refuse_mirror.swap(false, Ordering::AcqRel) {
                return Err(CaptureError::Capture("refused".into()));
            }
            Ok(())
        }

        fn unmirror(&self, physical: u32) -> Result<(), CaptureError> {
            self.0.record(DisplayStep::Unmirror(physical));
            *self.0.mirrored.lock().unwrap() = None;
            Ok(())
        }
    }

    fn fake_displays() -> (Arc<FakeDisplays>, Arc<dyn DisplaySystem>) {
        let fake = Arc::new(FakeDisplays::default());
        (fake.clone(), Arc::new(FakeHandle(fake)))
    }

    #[derive(Clone, Debug, PartialEq)]
    enum StageStep {
        Stage {
            pid: i32,
            window_id: Option<u32>,
            display_id: u32,
        },
        Refit {
            pid: i32,
            window_id: Option<u32>,
            display_id: u32,
        },
        Restore {
            pid: i32,
            window_id: Option<u32>,
            x: f64,
            y: f64,
            width: f64,
            height: f64,
            was_minimized: bool,
        },
    }

    struct FakeStager {
        steps: StdMutex<Vec<StageStep>>,
        /// Optional shared event log with [`FakeDisplays`] to assert cross-system ordering.
        shared_log: Option<Arc<StdMutex<Vec<String>>>>,
        /// Per-(pid, requested_wid) frame returned on each stage call; a second
        /// stage on the same window simulates reading the virtual-display frame.
        stage_count: StdMutex<HashMap<i32, usize>>,
        apps: StdMutex<RunningAppsSnapshot>,
    }

    impl FakeStager {
        fn new(shared_log: Option<Arc<StdMutex<Vec<String>>>>) -> Self {
            Self {
                steps: StdMutex::new(Vec::new()),
                shared_log,
                stage_count: StdMutex::new(HashMap::new()),
                apps: StdMutex::new(RunningAppsSnapshot {
                    accessibility_granted: true,
                    apps: vec![
                        zeron_capture::RunningApp {
                            pid: 10,
                            bundle_id: Some("com.apple.Safari".into()),
                            name: "Safari".into(),
                            active: true,
                            icon_png: Some("cG5n".into()),
                            windows: vec![
                                zeron_capture::AppWindow {
                                    window_id: 101,
                                    title: "Docs".into(),
                                    width: 1200.0,
                                    height: 800.0,
                                    minimized: false,
                                },
                                zeron_capture::AppWindow {
                                    window_id: 102,
                                    title: "Settings".into(),
                                    width: 600.0,
                                    height: 500.0,
                                    minimized: true,
                                },
                            ],
                        },
                        zeron_capture::RunningApp {
                            pid: 20,
                            bundle_id: Some("com.apple.Terminal".into()),
                            name: "Terminal".into(),
                            active: false,
                            icon_png: None,
                            windows: vec![zeron_capture::AppWindow {
                                window_id: 201,
                                title: "zsh".into(),
                                width: 900.0,
                                height: 600.0,
                                minimized: false,
                            }],
                        },
                    ],
                }),
            }
        }

        fn steps(&self) -> Vec<StageStep> {
            self.steps.lock().unwrap().clone()
        }
    }

    struct FakeStagerHandle(Arc<FakeStager>);

    impl WindowStager for FakeStagerHandle {
        fn list_apps(&self) -> Result<RunningAppsSnapshot, CaptureError> {
            Ok(self.0.apps.lock().unwrap().clone())
        }

        fn stage_window(
            &self,
            pid: i32,
            window_id: Option<u32>,
            display_id: u32,
        ) -> Result<StagedWindow, CaptureError> {
            self.0.steps.lock().unwrap().push(StageStep::Stage {
                pid,
                window_id,
                display_id,
            });
            let mut counts = self.0.stage_count.lock().unwrap();
            let count = counts.entry(pid).or_insert(0);
            *count += 1;
            let seen_before = *count > 1;
            let resolved_wid = window_id.unwrap_or((pid as u32) * 10 + 1);
            // First time staged: original Mac monitor frame. Subsequent times:
            // simulates the window already sitting on the virtual display, so
            // re-focus must preserve the original Mac frame instead of this one!
            let (x, y, w, h, was_minimized) = if seen_before {
                (2000.0, 28.0, 640.0, 1216.0, false)
            } else {
                (
                    f64::from(pid) * 10.0,
                    50.0,
                    1200.0,
                    800.0,
                    resolved_wid == 102,
                )
            };
            Ok(StagedWindow {
                pid,
                window_id: Some(resolved_wid),
                title: Some(format!("Win-{resolved_wid}")),
                app_name: Some(format!("App-{pid}")),
                original_x: x,
                original_y: y,
                original_width: w,
                original_height: h,
                was_minimized,
            })
        }

        fn refit_window(
            &self,
            staged: &StagedWindow,
            display_id: u32,
        ) -> Result<(), CaptureError> {
            self.0.steps.lock().unwrap().push(StageStep::Refit {
                pid: staged.pid,
                window_id: staged.window_id,
                display_id,
            });
            if let Some(log) = &self.0.shared_log {
                log.lock()
                    .unwrap()
                    .push(format!("refit:{}:{display_id}", staged.pid));
            }
            Ok(())
        }

        fn restore_window(&self, staged: &StagedWindow) -> Result<(), CaptureError> {
            self.0.steps.lock().unwrap().push(StageStep::Restore {
                pid: staged.pid,
                window_id: staged.window_id,
                x: staged.original_x,
                y: staged.original_y,
                width: staged.original_width,
                height: staged.original_height,
                was_minimized: staged.was_minimized,
            });
            if let Some(log) = &self.0.shared_log {
                log.lock().unwrap().push(format!("restore:{}", staged.pid));
            }
            Ok(())
        }
    }

    fn fake_stager(
        shared_log: Option<Arc<StdMutex<Vec<String>>>>,
    ) -> (Arc<FakeStager>, Arc<dyn WindowStager>) {
        let fake = Arc::new(FakeStager::new(shared_log));
        (fake.clone(), Arc::new(FakeStagerHandle(fake)))
    }

    fn hub_with_stager(stager: Arc<dyn WindowStager>) -> ScreenHub {
        let mut hub = ScreenHub::new();
        hub.stager = stager;
        hub
    }

    #[tokio::test]
    async fn app_mode_switch_restores_previous_and_marks_staged_window() {
        let (fake, stager) = fake_stager(None);
        let hub = hub_with_stager(stager);
        let (_stop, _pixels) = park_session(&hub, ScreenRole::Share, "s1").await;
        let _wanted = park_virtual_display(&hub, VirtualDisplaySpec::for_view(402, 781), 77).await;

        // Stage Safari window 101.
        let first = hub
            .focus_app(FocusScreenAppParams {
                session_id: "s1".into(),
                pid: Some(10),
                window_id: Some(101),
            })
            .await
            .expect("stage Safari");
        assert_eq!(
            first,
            FocusScreenAppResult {
                staged: true,
                pid: Some(10),
                window_id: Some(101),
                title: Some("Win-101".into()),
                app_name: Some("App-10".into()),
            }
        );

        // ListScreenApps marks Safari window 101 as staged and all others false.
        let listed = hub.list_apps(Some("s1")).await.expect("list apps");
        assert!(listed.accessibility_granted);
        assert!(listed.apps[0].windows[0].staged);
        assert!(!listed.apps[0].windows[1].staged);
        assert!(!listed.apps[1].windows[0].staged);

        // Switching to Terminal restores Safari first, then stages Terminal.
        let second = hub
            .focus_app(FocusScreenAppParams {
                session_id: "s1".into(),
                pid: Some(20),
                window_id: Some(201),
            })
            .await
            .expect("stage Terminal");
        assert_eq!(second.pid, Some(20));
        assert_eq!(second.window_id, Some(201));

        assert_eq!(
            fake.steps(),
            vec![
                StageStep::Stage {
                    pid: 10,
                    window_id: Some(101),
                    display_id: 77,
                },
                StageStep::Restore {
                    pid: 10,
                    window_id: Some(101),
                    x: 100.0,
                    y: 50.0,
                    width: 1200.0,
                    height: 800.0,
                    was_minimized: false,
                },
                StageStep::Stage {
                    pid: 20,
                    window_id: Some(201),
                    display_id: 77,
                },
            ]
        );
    }

    #[tokio::test]
    async fn app_mode_refocus_preserves_original_frame_and_pid_none_unstages() {
        let (fake, stager) = fake_stager(None);
        let hub = hub_with_stager(stager);
        let (_stop, _pixels) = park_session(&hub, ScreenRole::Share, "s1").await;
        let _wanted = park_virtual_display(&hub, VirtualDisplaySpec::for_view(402, 781), 88).await;

        // Stage minimized Safari window 102: original Mac frame is (100, 50, 1200, 800, minimized=true).
        hub.focus_app(FocusScreenAppParams {
            session_id: "s1".into(),
            pid: Some(10),
            window_id: Some(102),
        })
        .await
        .expect("initial stage");

        // Re-focusing the same window does NOT restore it first and MUST keep the
        // original Mac frame (not the virtual display frame returned on the 2nd stage).
        hub.focus_app(FocusScreenAppParams {
            session_id: "s1".into(),
            pid: Some(10),
            window_id: Some(102),
        })
        .await
        .expect("re-focus same window");

        // Unstaging with pid: None restores the preserved original Mac frame!
        let unstaged = hub
            .focus_app(FocusScreenAppParams {
                session_id: "s1".into(),
                pid: None,
                window_id: None,
            })
            .await
            .expect("unstage");
        assert_eq!(
            unstaged,
            FocusScreenAppResult {
                staged: false,
                pid: None,
                window_id: None,
                title: None,
                app_name: None,
            }
        );

        assert_eq!(
            fake.steps(),
            vec![
                StageStep::Stage {
                    pid: 10,
                    window_id: Some(102),
                    display_id: 88,
                },
                StageStep::Stage {
                    pid: 10,
                    window_id: Some(102),
                    display_id: 88,
                },
                StageStep::Restore {
                    pid: 10,
                    window_id: Some(102),
                    x: 100.0,
                    y: 50.0,
                    width: 1200.0,
                    height: 800.0,
                    was_minimized: true,
                },
            ]
        );

        // Unstaging again when nothing is staged is a clean no-op.
        let noop = hub
            .focus_app(FocusScreenAppParams {
                session_id: "s1".into(),
                pid: None,
                window_id: None,
            })
            .await
            .expect("noop unstage");
        assert!(!noop.staged);
        assert_eq!(fake.steps().len(), 3);
    }

    #[tokio::test]
    async fn app_mode_requires_virtual_display_session() {
        let (_, stager) = fake_stager(None);
        let hub = hub_with_stager(stager);
        let (_stop, _pixels) = park_session(&hub, ScreenRole::Share, "mirrored").await;

        let err = hub
            .focus_app(FocusScreenAppParams {
                session_id: "mirrored".into(),
                pid: Some(10),
                window_id: None,
            })
            .await
            .expect_err("mirrored share cannot stage app windows");
        assert!(err.to_string().contains("virtual-display"), "{err}");
    }

    #[tokio::test]
    async fn virtual_screen_resize_refits_and_stop_or_drop_restores_before_display_removal() {
        let timeline: Arc<StdMutex<Vec<String>>> = Arc::default();

        struct LoggedDisplays {
            next_id: AtomicU32,
            log: Arc<StdMutex<Vec<String>>>,
        }
        struct LoggedDisplay {
            id: u32,
            log: Arc<StdMutex<Vec<String>>>,
        }
        impl MadeDisplay for LoggedDisplay {
            fn display_id(&self) -> u32 {
                self.id
            }
        }
        impl Drop for LoggedDisplay {
            fn drop(&mut self) {
                self.log
                    .lock()
                    .unwrap()
                    .push(format!("remove_display:{}", self.id));
            }
        }
        impl DisplaySystem for LoggedDisplays {
            fn create(
                &self,
                _spec: VirtualDisplaySpec,
            ) -> Result<Box<dyn MadeDisplay>, CaptureError> {
                let id = 200 + self.next_id.fetch_add(1, Ordering::AcqRel);
                self.log
                    .lock()
                    .unwrap()
                    .push(format!("create_display:{id}"));
                Ok(Box::new(LoggedDisplay {
                    id,
                    log: self.log.clone(),
                }))
            }
            fn capturable(&self, _display_id: u32) -> bool {
                true
            }
            fn mirror_target(&self, _requested: Option<u32>) -> Option<u32> {
                None
            }
            fn mirror(&self, _physical: u32, _onto: u32) -> Result<(), CaptureError> {
                Ok(())
            }
            fn unmirror(&self, _physical: u32) -> Result<(), CaptureError> {
                Ok(())
            }
        }

        let displays: Arc<dyn DisplaySystem> = Arc::new(LoggedDisplays {
            next_id: AtomicU32::new(0),
            log: timeline.clone(),
        });
        let (fake_stager_inner, stager) = fake_stager(Some(timeline.clone()));

        // Case 1: resize triggers refit, and explicit remove() restores BEFORE dropping display.
        let mut screen = VirtualScreen::create(
            VirtualDisplaySpec::for_view(402, 781),
            None,
            displays.clone(),
            stager.clone(),
            Arc::default(),
        )
        .await
        .expect("create");
        let share = screen.share();
        *share.staged.lock().unwrap() = Some(StagedWindow {
            pid: 10,
            window_id: Some(101),
            title: Some("Docs".into()),
            app_name: Some("Safari".into()),
            original_x: 100.0,
            original_y: 50.0,
            original_width: 1200.0,
            original_height: 800.0,
            was_minimized: false,
        });

        screen
            .replace(VirtualDisplaySpec::for_view(750, 381))
            .await
            .expect("resize");
        assert_eq!(screen.display_id(), 201);

        screen.remove().await;

        assert_eq!(
            *timeline.lock().unwrap(),
            vec![
                "create_display:200",
                "remove_display:200",
                "create_display:201",
                "refit:10:201",
                "restore:10",
                "remove_display:201",
            ]
        );
        assert_eq!(fake_stager_inner.steps().len(), 2);

        // Case 2: Drop (e.g. task abort / engine shutdown) also restores BEFORE dropping display.
        timeline.lock().unwrap().clear();
        let screen2 = VirtualScreen::create(
            VirtualDisplaySpec::for_view(402, 781),
            None,
            displays,
            stager,
            Arc::default(),
        )
        .await
        .expect("create 2");
        let share2 = screen2.share();
        *share2.staged.lock().unwrap() = Some(StagedWindow {
            pid: 20,
            window_id: Some(201),
            title: Some("zsh".into()),
            app_name: Some("Terminal".into()),
            original_x: 200.0,
            original_y: 60.0,
            original_width: 900.0,
            original_height: 600.0,
            was_minimized: false,
        });
        drop(screen2);

        assert_eq!(
            *timeline.lock().unwrap(),
            vec!["create_display:202", "restore:20", "remove_display:202"]
        );
    }

    #[tokio::test]
    async fn a_fitted_mirror_follows_its_display_and_reverts_before_it_goes() {
        use DisplayStep::{Create, Mirror, Remove, Unmirror};
        let (fake, displays) = fake_displays();
        let (_, stager) = fake_stager(None);
        let portrait = VirtualDisplaySpec::for_view(402, 781);
        let mut screen = VirtualScreen::create(
            portrait,
            Some(FakeDisplays::MONITOR),
            displays,
            stager,
            Arc::default(),
        )
        .await
        .expect("create");
        assert!(screen.share().fitted);
        assert_eq!(fake.mirrored(), Some(100));
        assert_eq!(
            fake.steps(),
            vec![
                Create(100),
                Mirror {
                    physical: 1,
                    onto: 100
                }
            ]
        );

        // A rotation: the monitor lets go of the old display before it goes,
        // and takes the new one once it is there.
        screen
            .replace(VirtualDisplaySpec::for_view(750, 381))
            .await
            .expect("resize");
        assert_eq!(screen.display_id(), 101);
        assert_eq!(fake.mirrored(), Some(101));
        assert_eq!(
            fake.steps()[2..],
            [
                Unmirror(1),
                Remove(100),
                Create(101),
                Mirror {
                    physical: 1,
                    onto: 101
                }
            ]
        );

        // Stop: the monitor is its own again before the display is removed.
        screen.remove().await;
        assert_eq!(fake.mirrored(), None);
        assert_eq!(fake.steps()[6..], [Unmirror(1), Remove(101)]);
    }

    #[tokio::test]
    async fn a_dropped_fitted_mirror_reverts_before_its_display_goes() {
        use DisplayStep::{Remove, Unmirror};
        let (fake, displays) = fake_displays();
        let (_, stager) = fake_stager(None);
        let screen = VirtualScreen::create(
            VirtualDisplaySpec::for_view(402, 781),
            Some(7),
            displays,
            stager,
            Arc::default(),
        )
        .await
        .expect("create");
        // The runtime dropping the worker at shutdown.
        drop(screen);
        assert_eq!(fake.mirrored(), None);
        assert_eq!(fake.steps()[2..], [Unmirror(7), Remove(100)]);
    }

    #[tokio::test]
    async fn a_refused_mirror_leaves_the_monitor_its_own() {
        use DisplayStep::{Create, Mirror, Remove, Unmirror};
        let (fake, displays) = fake_displays();
        let (_, stager) = fake_stager(None);
        fake.refuse_mirror.store(true, Ordering::Release);
        let made = VirtualScreen::create(
            VirtualDisplaySpec::for_view(402, 781),
            Some(FakeDisplays::MONITOR),
            displays.clone(),
            stager.clone(),
            Arc::default(),
        )
        .await;
        assert!(made.is_err());
        assert_eq!(fake.mirrored(), None);
        assert_eq!(
            fake.steps(),
            vec![
                Create(100),
                Mirror {
                    physical: 1,
                    onto: 100
                },
                Unmirror(1),
                Remove(100)
            ]
        );

        // Refused on a resize instead: the share ends with the monitor reverted.
        let mut screen = VirtualScreen::create(
            VirtualDisplaySpec::for_view(402, 781),
            Some(FakeDisplays::MONITOR),
            displays,
            stager,
            Arc::default(),
        )
        .await
        .expect("create");
        fake.refuse_mirror.store(true, Ordering::Release);
        assert!(
            screen
                .replace(VirtualDisplaySpec::for_view(750, 381))
                .await
                .is_err()
        );
        assert_eq!(fake.mirrored(), None);
        screen.remove().await;
        assert_eq!(fake.mirrored(), None);
        assert_eq!(fake.steps().last(), Some(&Remove(102)));
        assert_eq!(
            fake.steps()
                .iter()
                .filter(|step| matches!(step, Mirror { .. }))
                .count(),
            3
        );
    }

    #[tokio::test]
    async fn a_new_display_never_touches_the_monitor() {
        let (fake, displays) = fake_displays();
        let (_, stager) = fake_stager(None);
        let mut screen = VirtualScreen::create(
            VirtualDisplaySpec::for_view(402, 781),
            None,
            displays,
            stager,
            Arc::default(),
        )
        .await
        .expect("create");
        assert!(!screen.share().fitted);
        screen
            .replace(VirtualDisplaySpec::for_view(750, 381))
            .await
            .expect("resize");
        screen.remove().await;
        assert_eq!(
            fake.steps(),
            vec![
                DisplayStep::Create(100),
                DisplayStep::Remove(100),
                DisplayStep::Create(101),
                DisplayStep::Remove(101)
            ]
        );
    }

    #[tokio::test]
    async fn a_fitted_share_says_so_when_started() {
        let hub = ScreenHub::new();
        let (_stop, _pixels) = park_session(&hub, ScreenRole::Share, "share").await;
        park_virtual_display(&hub, VirtualDisplaySpec::for_view(402, 781), 42).await;
        let start = |hub: &ScreenHub| {
            let hub = hub.clone();
            async move {
                hub.inner
                    .lock()
                    .await
                    .share
                    .as_ref()
                    .unwrap()
                    .start(ScreenRole::Share)
            }
        };
        assert!(!start(&hub).await.fitted_mirror);
        hub.inner
            .lock()
            .await
            .share
            .as_mut()
            .unwrap()
            .virtual_display
            .as_mut()
            .unwrap()
            .fitted = true;
        let fitted = start(&hub).await;
        assert!(fitted.fitted_mirror);
        assert!(fitted.virtual_display.is_some());
    }

    #[tokio::test]
    async fn resizing_a_screen_share_asks_the_worker_for_the_new_display() {
        let hub = ScreenHub::new();
        let (_stop, _pixels) = park_session(&hub, ScreenRole::Share, "share").await;
        let portrait = VirtualDisplaySpec::for_view(402, 781);
        let mut wanted = park_virtual_display(&hub, portrait, 42).await;
        assert_eq!(hub.virtual_display_ids().await, vec![42]);
        let start = hub
            .inner
            .lock()
            .await
            .share
            .as_ref()
            .unwrap()
            .start(ScreenRole::Share);
        assert_eq!(start.virtual_display, Some(wire_virtual_display(portrait)));

        // Rotating the phone: the reply names the display the share moves to,
        // and the worker is woken with it.
        let landscape = ScreenViewport::new(750, 381);
        let resized = hub
            .resize_display("share", landscape)
            .await
            .expect("resize");
        assert_eq!(
            resized,
            ScreenVirtualDisplay {
                width: 1260,
                height: 640,
                scale: 2
            }
        );
        assert!(wanted.has_changed().unwrap());
        assert_eq!(
            *wanted.borrow_and_update(),
            VirtualDisplaySpec::for_view(750, 381)
        );

        // The same view again is not a resize.
        hub.resize_display("share", landscape)
            .await
            .expect("resize");
        assert!(!wanted.has_changed().unwrap());

        assert!(hub.resize_display("someone-else", landscape).await.is_err());
    }

    #[tokio::test]
    async fn a_desktop_window_screen_share_gets_a_life_size_display() {
        let hub = ScreenHub::new();
        let (_stop, _pixels) = park_session(&hub, ScreenRole::Share, "share").await;
        let mut wanted =
            park_virtual_display(&hub, VirtualDisplaySpec::for_desktop_view(1200, 800), 42).await;
        let resized = hub
            .resize_display("share", ScreenViewport::desktop(1400, 900))
            .await
            .expect("resize");
        assert_eq!(
            resized,
            ScreenVirtualDisplay {
                width: 1400,
                height: 900,
                scale: 2
            }
        );
        assert_eq!(
            *wanted.borrow_and_update(),
            VirtualDisplaySpec::for_desktop_view(1400, 900)
        );
        // The same size from a phone is a denser desktop.
        let phone = hub
            .resize_display("share", ScreenViewport::new(1400, 900))
            .await
            .expect("resize");
        assert_eq!((phone.width, phone.height), (1750, 1126));
    }

    #[tokio::test]
    async fn a_mirrored_screen_share_has_no_display_to_resize() {
        let hub = ScreenHub::new();
        let (_stop, _pixels) = park_session(&hub, ScreenRole::Share, "share").await;
        let view = ScreenViewport::new(402, 781);
        assert!(hub.resize_display("share", view).await.is_err());
        assert!(hub.virtual_display_ids().await.is_empty());
        let start = hub
            .inner
            .lock()
            .await
            .share
            .as_ref()
            .unwrap()
            .start(ScreenRole::Share);
        assert_eq!(start.virtual_display, None);
    }

    #[test]
    fn quality_tiers_turn_with_a_portrait_virtual_display() {
        let spec = VirtualDisplaySpec::for_view(402, 781);
        let ladder = QualityLadder::share_virtual(7, spec, false);
        let lowest = &ladder.tiers[0];
        // 640 x 1244 points at 2x, fitted inside 720 x 1280 instead of 1280 x 720.
        assert_eq!((lowest.width, lowest.height), (658, 1280));
        assert_eq!(lowest.display_id, Some(7));
        let top = ladder.current();
        assert!(top.width <= spec.pixel_width() && top.height <= spec.pixel_height());
        assert!(top.height > top.width);

        // A monitor that happens to be portrait is mirrored as it always was.
        let mirrored =
            QualityLadder::share(Some(7), spec.pixel_width(), spec.pixel_height(), false);
        assert_eq!(mirrored.tiers[0].height, 720);

        // Landscape virtual displays use the same boxes as a monitor.
        let wide = VirtualDisplaySpec::for_view(750, 381);
        let virtual_tiers = QualityLadder::share_virtual(7, wide, false).tiers;
        let monitor_tiers =
            QualityLadder::share(Some(7), wide.pixel_width(), wide.pixel_height(), false).tiers;
        assert_eq!(virtual_tiers, monitor_tiers);
    }

    /// A phone sends its whole view and stretches the picture the last
    /// fraction to cover it (`ScreenPictureLayout.fillTolerance` on iOS, 1%).
    /// That only works if what is sent is the view's shape: through the
    /// display's rounding to even points and each tier's to even pixels.
    #[test]
    fn every_tier_of_a_virtual_display_keeps_the_shape_of_the_view() {
        let views = [
            // An iPhone Duo's outer screen and its inner one, upright and
            // sideways, and the inner one's far half when it is half-folded.
            (466, 678),
            (678, 466),
            (669, 951),
            (951, 669),
            (669, 465),
            // An iPhone and an iPad, edge to edge.
            (402, 874),
            (874, 402),
            (820, 1180),
            (1180, 820),
        ];
        for (width, height) in views {
            let view = f64::from(width) / f64::from(height);
            let spec = display_spec(ScreenViewport::new(width, height));
            let ladder = QualityLadder::share_virtual(7, spec, false);
            assert!(ladder.tiers.len() > 1, "{width}x{height} has one tier");
            for tier in &ladder.tiers {
                let sent = f64::from(tier.width) / f64::from(tier.height);
                assert!(
                    (sent / view - 1.0).abs() < 0.005,
                    "a {width}x{height} view got {spec:?}, sent as {}x{}",
                    tier.width,
                    tier.height
                );
            }
        }
    }

    #[tokio::test]
    async fn local_viewers_count_as_watching() {
        let hub = ScreenHub::new();
        let (_stop, pixels) = park_session(&hub, ScreenRole::Preview, "preview").await;
        assert!(!has_local_viewer(&pixels), "the hub's own receiver");
        let view = hub.attach_local("preview", "token").await.unwrap();
        assert!(has_local_viewer(&pixels));
        drop(view);
        assert!(!has_local_viewer(&pixels));
        assert!(hub.attach_local("preview", "wrong").await.is_none());
    }

    #[tokio::test]
    async fn an_ended_session_leaves_its_slot_empty() {
        let hub = ScreenHub::new();
        let (mut stop, _pixels) = park_session(&hub, ScreenRole::Share, "share").await;
        let (_other, _other_pixels) = park_session(&hub, ScreenRole::Preview, "preview").await;
        assert!(hub.apply_answer("share", "").await);
        assert!(hub.attach_local("share", "token").await.is_some());
        assert!(slot(&mut *hub.inner.lock().await, ScreenRole::Share).is_some());

        // What the worker does when it stops by itself.
        stop.close();
        assert!(!hub.apply_answer("share", "").await);
        assert!(hub.attach_local("share", "token").await.is_none());
        // `start` and `stop` reach the session through `slot`: Start sees no
        // session and captures afresh.
        assert!(slot(&mut *hub.inner.lock().await, ScreenRole::Share).is_none());
        // The other role is untouched.
        assert!(hub.apply_answer("preview", "").await);
    }

    #[test]
    fn share_quality_starts_at_4k30_and_keeps_60_as_a_promotion() {
        let quality = QualityLadder::share(None, 5120, 2880, false);
        let current = quality.current();
        assert_eq!(
            (current.width, current.height, current.fps),
            (4096, 2304, 30)
        );
        let promoted = quality.tiers.last().unwrap();
        assert_eq!(
            (promoted.width, promoted.height, promoted.fps),
            (4096, 2304, 60)
        );
        assert!(!current.shows_cursor);
    }

    #[test]
    fn sustained_renderer_pressure_steps_quality_down() {
        let mut quality = QualityLadder::share(None, 3024, 1964, false);
        let initial = quality.current;
        let feedback = Feedback {
            frames_complete: 30,
            render_dropped: 6,
            ..Feedback::default()
        };
        assert!(
            quality
                .observe(
                    &feedback,
                    quality.current().bitrate,
                    0,
                    Duration::from_secs(1)
                )
                .is_none()
        );
        assert!(
            quality
                .observe(
                    &feedback,
                    quality.current().bitrate,
                    0,
                    Duration::from_secs(2)
                )
                .is_none()
        );
        assert_eq!(
            quality.observe(
                &feedback,
                quality.current().bitrate,
                0,
                Duration::from_secs(3)
            ),
            Some((initial - 1, TierChange::ViewerPressure))
        );
    }

    /// A host whose encoder cannot keep the native tier at frame rate steps
    /// down on its own capture drops, and a later healthy stretch does not
    /// climb back into the tier that stuttered.
    #[test]
    fn capture_pressure_steps_down_and_caps_promotion() {
        let mut quality = QualityLadder::share(None, 3456, 2234, false);
        let native = quality.current;
        let clean = Feedback {
            frames_complete: 30,
            rtt_micros: Some(20_000),
            ..Feedback::default()
        };
        let bitrate = quality.current().bitrate;
        for second in 1..QUALITY_DOWNSHIFT_REPORTS {
            assert!(
                quality
                    .observe(&clean, bitrate, 6, Duration::from_secs(u64::from(second)))
                    .is_none()
            );
        }
        let step = quality.observe(&clean, bitrate, 6, Duration::from_secs(3));
        assert_eq!(step, Some((native - 1, TierChange::CapturePressure)));
        quality.commit(native - 1, Duration::from_secs(3));

        let bitrate = quality.current().bitrate;
        let mut promoted = None;
        for second in 4..(4 + u64::from(QUALITY_UPSHIFT_REPORTS) * 3) {
            if let Some(change) = quality.observe(&clean, bitrate, 0, Duration::from_secs(second)) {
                promoted = Some(change);
            }
        }
        assert_eq!(
            promoted, None,
            "promotion must stop below the capture ceiling"
        );

        // The ladder still promotes below the ceiling: from two tiers down,
        // one clean minute climbs exactly one step, back to the sustainable tier.
        quality.commit(native - 2, Duration::from_secs(400));
        let bitrate = quality.current().bitrate;
        let mut promoted = None;
        for second in 410..500 {
            if let Some(change) = quality.observe(&clean, bitrate, 0, Duration::from_secs(second)) {
                promoted = Some(change);
                quality.commit(change.0, Duration::from_secs(second));
            }
        }
        assert_eq!(promoted, Some((native - 1, TierChange::Promotion)));
    }

    #[test]
    fn feedback_aggregation_uses_the_worst_viewer() {
        let mut viewers = HashMap::from([
            (
                "fast".to_string(),
                ViewerFeedbackState {
                    feedback_capable: true,
                    last_seen: Duration::ZERO,
                    last_report_id: Some(1),
                    pending: Some(Feedback {
                        frames_complete: 60,
                        rtt_micros: Some(20_000),
                        ..Feedback::default()
                    }),
                },
            ),
            (
                "slow".to_string(),
                ViewerFeedbackState {
                    feedback_capable: true,
                    last_seen: Duration::ZERO,
                    last_report_id: Some(1),
                    pending: Some(Feedback {
                        frames_complete: 24,
                        frames_dropped: 6,
                        render_dropped: 4,
                        decode_latency_micros: 120_000,
                        rtt_micros: Some(90_000),
                        ..Feedback::default()
                    }),
                },
            ),
        ]);
        let aggregate = aggregate_feedback(&mut viewers, 9, Duration::ZERO).unwrap();
        assert_eq!(aggregate.report_id, 9);
        assert_eq!(aggregate.frames_complete, 24);
        assert_eq!(aggregate.frames_dropped, 6);
        assert_eq!(aggregate.render_dropped, 4);
        assert_eq!(aggregate.decode_latency_micros, 120_000);
        assert_eq!(aggregate.rtt_micros, Some(90_000));
        assert!(viewers.values().all(|viewer| viewer.pending.is_none()));
    }

    #[test]
    fn quality_downshift_never_raises_congested_bitrate() {
        // Network-limited: the congested rate travels with the downshift.
        assert_eq!(transition_bitrate(true, 2_500_000, 10_000_000), 2_500_000);
        assert_eq!(transition_bitrate(true, 12_000_000, 10_000_000), 10_000_000);
        // Capture/viewer-limited or promoting: the tier starts at nominal.
        assert_eq!(transition_bitrate(false, 2_500_000, 10_000_000), 10_000_000);
    }

    #[test]
    fn candidate_addresses_prefer_loopback_then_lan_before_cgnat() {
        let default = "192.168.1.10".parse().unwrap();
        assert!(
            candidate_ip_rank("127.0.0.1".parse().unwrap(), Some(default))
                < candidate_ip_rank(default, Some(default))
        );
        assert!(
            candidate_ip_rank(default, Some(default))
                < candidate_ip_rank("100.96.12.8".parse().unwrap(), Some(default))
        );
        assert!(
            candidate_ip_rank("192.168.50.2".parse().unwrap(), Some(default))
                < candidate_ip_rank("100.96.12.8".parse().unwrap(), Some(default))
        );
        let overlay = "100.64.1.1".parse().unwrap();
        assert!(
            candidate_ip_rank("10.0.0.5".parse().unwrap(), Some(overlay))
                < candidate_ip_rank(overlay, Some(overlay))
        );
        assert!(is_cgnat("100.127.255.255".parse().unwrap()));
        assert!(!is_cgnat("100.128.0.1".parse().unwrap()));
    }

    #[tokio::test]
    async fn cold_stun_offer_ships_host_candidates_only() {
        crate::screen::stun::clear_reflexive_cache_for_test();
        let started = std::time::Instant::now();
        let candidates = gather_candidates(9).await;
        assert!(started.elapsed() < std::time::Duration::from_millis(200));
        assert!(!candidates.is_empty());
        assert!(
            candidates
                .iter()
                .all(|candidate| candidate.kind == CandidateKind::Host)
        );
    }

    #[test]
    fn wire_frame_ids_are_monotonic_across_restarts_and_preserve_drops() {
        let mut sequence = WireFrameSequence::default();
        assert_eq!(sequence.map(0), 0);
        assert_eq!(sequence.map(2), 2);
        assert_eq!(sequence.replay_id(), 3);
        assert_eq!(sequence.map(3), 4);
        sequence.begin_generation();
        assert_eq!(sequence.map(0), 5);
        assert_eq!(sequence.map(3), 8);
    }

    /// Asking for capability can raise the Screen Recording prompt on macOS.
    #[tokio::test]
    #[cfg_attr(target_os = "macos", ignore = "needs the Screen Recording grant")]
    async fn unsupported_or_denied_is_typed() {
        let hub = ScreenHub::new();
        let cap = hub.capability().await;
        match preflight_screen_capture_permission() {
            Err(CaptureError::Unsupported) => {
                assert!(!cap.supported);
                assert_eq!(cap.permission, ScreenPermission::Unsupported);
                let err = hub
                    .start(ScreenRole::Preview, None, None, false)
                    .await
                    .unwrap_err();
                assert_eq!(err, CaptureError::Unsupported);
            }
            Ok(ScreenCapturePermission::Denied) => {
                assert!(cap.supported);
                assert!(!cap.can_share);
            }
            Ok(ScreenCapturePermission::Granted) => {
                assert_eq!(cap.can_share, cap.display_count > 0);
            }
            Err(_) => {}
        }
    }

    struct QuicViewerHarness {
        frames: watch::Sender<Option<EncodedVideoFrame>>,
        connection: quinn::Connection,
        signals: mpsc::Receiver<ViewerSignal>,
        _fans: broadcast::Sender<FanEvent>,
        _client: quinn::Endpoint,
        _control: (quinn::SendStream, quinn::RecvStream),
        server: JoinHandle<()>,
    }

    impl Drop for QuicViewerHarness {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    /// One viewer dialled into [`serve_quic_viewer`], past the handshake.
    async fn quic_viewer() -> QuicViewerHarness {
        let host = quic::start_host_probing(0, None).await.expect("quic host");
        let (fans_tx, _) = broadcast::channel::<FanEvent>(8);
        let (frames, frame_rx) = watch::channel::<Option<EncodedVideoFrame>>(None);
        let (signal_tx, mut signals) = mpsc::channel::<ViewerSignal>(64);
        let endpoint = host.endpoint.clone();
        let fans = fans_tx.subscribe();
        let server = tokio::spawn(async move {
            let incoming = endpoint.accept().await.expect("viewer dials");
            serve_quic_viewer(
                incoming,
                "token".into(),
                None,
                None,
                fans,
                frame_rx,
                signal_tx,
            )
            .await;
        });

        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, host.port));
        let (client, connection) = quic::connect(addr, &host.cert_sha256_hex)
            .await
            .expect("connect");
        let (mut control, control_rx) = connection.open_bi().await.expect("control stream");
        media::write_handshake(&mut control, "token")
            .await
            .expect("handshake");
        tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(signal) = signals.recv().await {
                if matches!(signal, ViewerSignal::Connected { .. }) {
                    return;
                }
            }
            panic!("signal channel closed");
        })
        .await
        .expect("host registers the viewer");
        QuicViewerHarness {
            frames,
            connection,
            signals,
            _fans: fans_tx,
            _client: client,
            _control: (control, control_rx),
            server,
        }
    }

    fn wire_frame(frame_id: u64, keyframe: bool, len: usize) -> EncodedVideoFrame {
        EncodedVideoFrame {
            frame_id,
            pts_micros: 0,
            keyframe,
            data: bytes::Bytes::from(vec![7_u8; len]),
        }
    }

    /// Frame ids of the video datagrams that arrive within `window`.
    async fn video_frame_ids(connection: &quinn::Connection, window: Duration) -> Vec<u64> {
        let mut ids = Vec::new();
        let deadline = tokio::time::Instant::now() + window;
        while let Ok(Ok(bytes)) =
            tokio::time::timeout_at(deadline, connection.read_datagram()).await
        {
            if let Ok(Datagram::Video(fragment)) = Datagram::decode(&bytes) {
                ids.push(fragment.frame_id);
            }
        }
        ids
    }

    #[tokio::test]
    async fn acked_keyframe_is_not_resent() {
        let viewer = quic_viewer().await;
        viewer.frames.send_replace(Some(wire_frame(1, true, 6_000)));

        let mut fragment_count = None;
        let mut received = 0_usize;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(700);
        while let Ok(Ok(bytes)) =
            tokio::time::timeout_at(deadline, viewer.connection.read_datagram()).await
        {
            let Ok(Datagram::Video(fragment)) = Datagram::decode(&bytes) else {
                continue;
            };
            assert_eq!(fragment.frame_id, 1);
            received += 1;
            let count = usize::from(fragment.fragment_count);
            fragment_count = Some(count);
            if received == count {
                viewer
                    .connection
                    .send_datagram(Datagram::KeyframeAck(1).encode().into())
                    .expect("ack datagram");
            }
        }

        let fragment_count = fragment_count.expect("keyframe arrived");
        assert_eq!(
            received, fragment_count,
            "an acknowledged keyframe must be sent exactly once"
        );
    }

    #[tokio::test]
    async fn a_viewer_that_missed_a_frame_gets_no_deltas_until_a_keyframe() {
        let mut viewer = quic_viewer().await;
        let window = Duration::from_millis(300);
        viewer.frames.send_replace(Some(wire_frame(1, true, 3_000)));
        let ids = video_frame_ids(&viewer.connection, window).await;
        assert!(!ids.is_empty() && ids.iter().all(|&id| id == 1));

        // Frame 2 never reached this viewer's send task (latest-wins slot).
        // Unacknowledged, keyframe 1 may be resent meanwhile; never frame 3.
        viewer.frames.send_replace(Some(wire_frame(3, false, 800)));
        let ids = video_frame_ids(&viewer.connection, window).await;
        assert!(!ids.contains(&3), "{ids:?}");
        let broke = tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                match viewer.signals.recv().await {
                    Some(ViewerSignal::ChainBroken { skipped }) => return skipped,
                    Some(_) => {}
                    None => panic!("signal channel closed"),
                }
            }
        })
        .await
        .expect("the host is told the chain broke");
        assert_eq!(broke, 1);

        viewer.frames.send_replace(Some(wire_frame(4, false, 800)));
        let ids = video_frame_ids(&viewer.connection, window).await;
        assert!(!ids.contains(&4), "{ids:?}");
        viewer.frames.send_replace(Some(wire_frame(5, true, 3_000)));
        let ids = video_frame_ids(&viewer.connection, window).await;
        assert!(ids.contains(&5), "{ids:?}");
        viewer.frames.send_replace(Some(wire_frame(6, false, 800)));
        let ids = video_frame_ids(&viewer.connection, window).await;
        assert!(ids.contains(&6), "the keyframe heals the chain: {ids:?}");
    }

    #[test]
    fn the_bitrate_may_fall_below_the_tier_floor() {
        let quality = QualityLadder::share(None, 3024, 1964, false);
        let settings = quality.abr_settings();
        assert_eq!(settings.min_bps, 350_000);
        assert!(settings.min_bps < quality.tier_floor_bps());
    }

    #[test]
    fn a_deferred_chain_break_is_retried_once_keyframes_may_follow() {
        let ms = Duration::from_millis;
        let mut policy = KeyframePolicy::default();
        policy.on_frame(ms(0), true);
        // Right behind a keyframe: deferred, not dropped.
        assert_eq!(policy.request(ms(100), true, false), KeyframeAction::Ignore);
        assert_eq!(policy.retry(ms(200), false), KeyframeAction::Ignore);
        assert_eq!(policy.retry(ms(450), false), KeyframeAction::Force);
        // One forced keyframe answers every break until it arrives.
        assert_eq!(policy.retry(ms(460), false), KeyframeAction::Ignore);
        assert_eq!(policy.request(ms(470), false, false), KeyframeAction::Ignore);
        policy.on_frame(ms(520), true);
        assert_eq!(policy.retry(ms(2_000), false), KeyframeAction::Ignore);
        // A viewer asking within the coalesce window of that keyframe has
        // not seen it yet.
        assert_eq!(policy.request(ms(600), false, false), KeyframeAction::Ignore);
        // A static screen answers from the cache.
        assert_eq!(policy.request(ms(2_000), false, true), KeyframeAction::Replay);
    }
}
