//! Display capture + VideoToolbox H.264 encode (copied from TinySrv).
//!
//! macOS: ScreenCaptureKit → H.264 High, realtime, no B-frames, Annex-B + SPS/PPS.
//! Other platforms: typed [`CaptureError::Unsupported`] — never invented frames.

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::{mpsc, watch};

mod app_windows;
mod decode;
mod desktop_coordinates;
mod display_mirror;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod macos_app_windows;
#[cfg(target_os = "macos")]
mod macos_display_mirror;
#[cfg(target_os = "macos")]
mod macos_virtual_display;
mod pixels;
#[cfg(not(target_os = "macos"))]
mod unsupported;
mod virtual_display;

#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(not(target_os = "macos"))]
use unsupported as platform;

/// Settings for one display-capture and video encoding pipeline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaptureConfig {
    /// `None` selects the main display.
    pub display_id: Option<u32>,
    pub width: u32,
    pub height: u32,
    pub fps: u16,
    /// Target video bitrate in bits per second.
    pub bitrate: u32,
    /// Maximum number of frames between keyframes.
    pub keyframe_interval: u32,
    /// Preferred codec. The pipeline falls back to H.264 when the platform
    /// cannot build an HEVC session, so [`VideoConfig::codec`] on the stream
    /// is the source of truth for what was actually negotiated.
    pub codec: VideoCodec,
    pub shows_cursor: bool,
    /// Capacity of the bounded event channel. Frames are dropped when its
    /// consumer falls behind so capture remains real-time.
    pub channel_capacity: usize,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            display_id: None,
            width: 1920,
            height: 1080,
            fps: 30,
            bitrate: 6_000_000,
            keyframe_interval: 60,
            codec: VideoCodec::Hevc,
            shows_cursor: true,
            channel_capacity: 8,
        }
    }
}

impl CaptureConfig {
    /// Low-rate thumbnail encode (~720p / TinySrv preview bitrate).
    #[must_use]
    pub fn preview(display_id: Option<u32>) -> Self {
        Self {
            display_id,
            width: 1280,
            height: 720,
            fps: 4,
            bitrate: 250_000,
            keyframe_interval: 8,
            codec: VideoCodec::Hevc,
            shows_cursor: true,
            channel_capacity: 4,
        }
    }

    /// One-shot capture for a still image: every frame is an IDR, and the
    /// bitrate is high enough that small UI text survives the encode. Nothing
    /// streams this, so wasting bits here costs only the milliseconds a single
    /// frame spends in the encoder.
    #[must_use]
    pub fn still(display_id: Option<u32>, width: u32, height: u32) -> Self {
        let (width, height) = even_cap(width, height, NATIVE_MAX_EDGE, NATIVE_MAX_EDGE);
        Self {
            display_id,
            width,
            height,
            fps: 8,
            bitrate: 80_000_000,
            keyframe_interval: 1,
            // Stills feed the BGRA decode path where H.264 keeps single-frame
            // latency predictable across every hardware generation.
            codec: VideoCodec::H264,
            shows_cursor: true,
            channel_capacity: 4,
        }
    }

    /// Full share at up to 4K and 30 fps. This conservative starting tier
    /// protects phone and desktop viewers; a healthy session may be promoted
    /// by the host's adaptive quality controller.
    #[must_use]
    pub fn share(display_id: Option<u32>, width: u32, height: u32) -> Self {
        Self::share_quality(
            display_id,
            width,
            height,
            SHARE_MAX_WIDTH,
            SHARE_MAX_HEIGHT,
            30,
        )
    }

    /// One adaptive share tier, fitted inside `max_width × max_height` while
    /// preserving the display aspect ratio.
    #[must_use]
    pub fn share_quality(
        display_id: Option<u32>,
        width: u32,
        height: u32,
        max_width: u32,
        max_height: u32,
        fps: u16,
    ) -> Self {
        let (width, height) = even_cap(
            width,
            height,
            max_width.min(SHARE_MAX_WIDTH),
            max_height.min(SHARE_MAX_HEIGHT),
        );
        let fps = fps.clamp(1, 60);
        Self {
            display_id,
            width,
            height,
            fps,
            bitrate: share_bitrate(width, height, fps).min(if fps > 30 {
                18_000_000
            } else {
                10_000_000
            }),
            keyframe_interval: u32::from(fps) * 2,
            codec: VideoCodec::Hevc,
            shows_cursor: true,
            channel_capacity: 8,
        }
    }

    /// Validates values before any platform API is called.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureError::InvalidConfiguration`] when a setting cannot be
    /// represented by `ScreenCaptureKit` or `VideoToolbox`.
    pub fn validate(&self) -> Result<()> {
        if self.width == 0 || self.height == 0 {
            return Err(CaptureError::InvalidConfiguration(
                "width and height must be non-zero".to_owned(),
            ));
        }
        if !self.width.is_multiple_of(2) || !self.height.is_multiple_of(2) {
            return Err(CaptureError::InvalidConfiguration(
                "H.264 width and height must be even".to_owned(),
            ));
        }
        if i32::try_from(self.width).is_err() || i32::try_from(self.height).is_err() {
            return Err(CaptureError::InvalidConfiguration(
                "width and height must fit in i32".to_owned(),
            ));
        }
        if self.fps == 0 {
            return Err(CaptureError::InvalidConfiguration(
                "fps must be non-zero".to_owned(),
            ));
        }
        if self.bitrate == 0 || i32::try_from(self.bitrate).is_err() {
            return Err(CaptureError::InvalidConfiguration(
                "bitrate must be non-zero and fit in i32".to_owned(),
            ));
        }
        if self.keyframe_interval == 0 || i32::try_from(self.keyframe_interval).is_err() {
            return Err(CaptureError::InvalidConfiguration(
                "keyframe interval must be non-zero and fit in i32".to_owned(),
            ));
        }
        if self.channel_capacity == 0 {
            return Err(CaptureError::InvalidConfiguration(
                "channel capacity must be non-zero".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Starting share bitrate: ~0.1 bits per pixel per frame (6 Mbps at
/// 1080p30), clamped to a range the ABR loop can steer from either side.
fn share_bitrate(width: u32, height: u32, fps: u16) -> u32 {
    let bits = u64::from(width) * u64::from(height) * u64::from(fps) / 10;
    u32::try_from(bits.clamp(2_000_000, 30_000_000)).unwrap_or(30_000_000)
}

fn even_cap(width: u32, height: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let mut w = width.max(2);
    let mut h = height.max(2);
    if w > max_w || h > max_h {
        let scale = (max_w as f64 / w as f64).min(max_h as f64 / h as f64);
        w = ((w as f64) * scale).round() as u32;
        h = ((h as f64) * scale).round() as u32;
    }
    (w & !1, h & !1)
}

/// A display that can be selected for capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayInfo {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub is_default: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ScreenCapturePermission {
    Granted,
    Denied,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoCodec {
    H264,
    Hevc,
}

/// Codec format that precedes frames using new parameter sets
/// (SPS/PPS for H.264; VPS/SPS/PPS for HEVC).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoConfig {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub fps: u16,
    pub parameter_sets: Vec<Vec<u8>>,
}

/// One owned encoded frame, ready for the P2P media path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncodedVideoFrame {
    pub frame_id: u64,
    pub pts_micros: u64,
    pub keyframe: bool,
    /// Annex-B access unit in the stream's negotiated codec.
    pub data: Bytes,
}

/// Ordered output from a capture session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaptureEvent {
    /// Emitted before frames that use a new codec format.
    VideoConfig(VideoConfig),
    /// Current cursor hotspot in encoded-framebuffer pixels.
    CursorPosition {
        x: u32,
        y: u32,
        visible: bool,
    },
    Frame(EncodedVideoFrame),
    /// An asynchronous capture or encoder error.
    Error(CaptureError),
    Stopped,
}

/// Bounded asynchronous receiver for capture events.
#[derive(Debug)]
pub struct CaptureStream {
    receiver: mpsc::Receiver<CaptureEvent>,
    pixels: watch::Receiver<Option<PixelFrame>>,
}

impl CaptureStream {
    #[must_use]
    pub(crate) const fn new(
        receiver: mpsc::Receiver<CaptureEvent>,
        pixels: watch::Receiver<Option<PixelFrame>>,
    ) -> Self {
        Self { receiver, pixels }
    }

    /// Latest raw captured frame, straight from `ScreenCaptureKit` with no
    /// encode. A watch slot rather than a queue: it retains exactly one
    /// buffer, so a slow (or absent) consumer can never exhaust the capture
    /// buffer pool. Only same-process viewers can use this — the encoded
    /// event stream stays the transportable representation.
    #[must_use]
    pub fn pixel_frames(&self) -> watch::Receiver<Option<PixelFrame>> {
        self.pixels.clone()
    }

    pub async fn recv(&mut self) -> Option<CaptureEvent> {
        self.receiver.recv().await
    }

    /// # Errors
    ///
    /// Returns Tokio's empty or disconnected error when no event is immediately
    /// available.
    pub fn try_recv(&mut self) -> std::result::Result<CaptureEvent, mpsc::error::TryRecvError> {
        self.receiver.try_recv()
    }

    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.receiver.is_closed()
    }

    #[must_use]
    pub fn into_receiver(self) -> mpsc::Receiver<CaptureEvent> {
        self.receiver
    }
}

/// Running platform capture. Dropping it performs a best-effort clean stop.
#[derive(Debug)]
pub struct RemoteDesktopCapture {
    platform: Option<platform::PlatformCapture>,
}

impl RemoteDesktopCapture {
    /// Starts capture without blocking the async executor.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid settings, denied permission, unavailable
    /// displays, or platform capture/encoder setup failures.
    pub async fn start(config: CaptureConfig) -> Result<(Self, CaptureStream)> {
        tokio::task::spawn_blocking(move || Self::start_blocking(&config))
            .await
            .map_err(|error| CaptureError::Worker(error.to_string()))?
    }

    /// Starts capture on the current thread.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid settings, denied permission, unavailable
    /// displays, or platform capture/encoder setup failures.
    pub fn start_blocking(config: &CaptureConfig) -> Result<(Self, CaptureStream)> {
        config.validate()?;
        let (capture, receiver, pixels) = platform::start(config)?;
        Ok((
            Self {
                platform: Some(capture),
            },
            CaptureStream::new(receiver, pixels),
        ))
    }

    #[must_use]
    pub const fn is_running(&self) -> bool {
        self.platform.is_some()
    }

    /// Changes the active `VideoToolbox` average bitrate without rebuilding the
    /// capture stream or encoder session.
    ///
    /// # Errors
    ///
    /// Returns an error when the bitrate is invalid, capture is stopped, or
    /// `VideoToolbox` rejects the live property update.
    pub fn set_bitrate(&self, bitrate_bps: u32) -> Result<()> {
        if bitrate_bps == 0 || i32::try_from(bitrate_bps).is_err() {
            return Err(CaptureError::InvalidConfiguration(
                "bitrate must be non-zero and fit in i32".to_owned(),
            ));
        }
        self.platform
            .as_ref()
            .ok_or_else(|| CaptureError::Capture("desktop capture is not running".to_owned()))?
            .set_bitrate(bitrate_bps)
    }

    /// Asks the encoder to emit a keyframe with the next captured frame, so a
    /// newly attached viewer gets a decodable picture immediately.
    ///
    /// # Errors
    ///
    /// Returns an error when capture is stopped.
    pub fn force_keyframe(&self) -> Result<()> {
        self.platform
            .as_ref()
            .ok_or_else(|| CaptureError::Capture("desktop capture is not running".to_owned()))?
            .force_keyframe()
    }

    /// Returns and clears frame drops caused by the bounded capture-event queue.
    #[must_use]
    pub fn take_dropped_frames(&self) -> u64 {
        self.platform
            .as_ref()
            .map_or(0, platform::PlatformCapture::take_dropped_frames)
    }

    /// Stops capture without blocking the async executor. Calling it more than
    /// once is harmless.
    ///
    /// # Errors
    ///
    /// Returns an error if `ScreenCaptureKit` cannot stop the active stream or
    /// the blocking worker cannot be joined.
    pub async fn stop(&mut self) -> Result<()> {
        let Some(capture) = self.platform.take() else {
            return Ok(());
        };
        tokio::task::spawn_blocking(move || capture.stop())
            .await
            .map_err(|error| CaptureError::Worker(error.to_string()))?
    }

    /// Stops capture on the current thread.
    ///
    /// # Errors
    ///
    /// Returns an error if `ScreenCaptureKit` cannot stop the active stream.
    pub fn stop_blocking(&mut self) -> Result<()> {
        self.platform
            .take()
            .map_or(Ok(()), platform::PlatformCapture::stop)
    }
}

impl Drop for RemoteDesktopCapture {
    fn drop(&mut self) {
        if let Some(capture) = self.platform.take() {
            let _ = capture.stop();
        }
    }
}

/// Checks screen-recording permission without prompting.
///
/// # Errors
///
/// Returns [`CaptureError::Unsupported`] on non-macOS platforms.
pub fn preflight_screen_capture_permission() -> Result<ScreenCapturePermission> {
    #[cfg(target_os = "macos")]
    {
        Ok(platform::preflight_permission())
    }
    #[cfg(not(target_os = "macos"))]
    {
        platform::preflight_permission()
    }
}

/// Requests screen-recording access from macOS.
///
/// macOS may present a system permission prompt. The returned value is the
/// access state reported immediately after the request.
///
/// # Errors
///
/// Returns [`CaptureError::Unsupported`] on non-macOS platforms.
pub fn request_screen_capture_permission() -> Result<ScreenCapturePermission> {
    #[cfg(target_os = "macos")]
    {
        Ok(platform::request_permission())
    }
    #[cfg(not(target_os = "macos"))]
    {
        platform::request_permission()
    }
}

/// Asks the window server for shareable content with no permission check in
/// front of it.
///
/// macOS only lists an application under Screen & System Audio Recording once
/// it has actually reached for the screen; asking politely first, and stopping
/// when the answer is no, leaves nothing for anyone to switch on. Call this to
/// put the app in that list.
///
/// # Errors
///
/// Returns the window server's refusal on a machine without the grant, and
/// [`CaptureError::Unsupported`] on non-macOS platforms.
pub fn provoke_permission_entry() -> Result<usize> {
    #[cfg(target_os = "macos")]
    {
        platform::provoke_permission_entry()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err(CaptureError::Unsupported)
    }
}

/// Lists selectable displays without blocking the async executor.
///
/// # Errors
///
/// Returns an error when permission is denied, display discovery fails, or the
/// platform is unsupported.
pub async fn available_displays() -> Result<Vec<DisplayInfo>> {
    tokio::task::spawn_blocking(available_displays_blocking)
        .await
        .map_err(|error| CaptureError::Worker(error.to_string()))?
}

/// Lists selectable displays on the current thread.
///
/// # Errors
///
/// Returns an error when permission is denied, display discovery fails, or the
/// platform is unsupported.
pub fn available_displays_blocking() -> Result<Vec<DisplayInfo>> {
    platform::available_displays()
}

/// Wakes the machine's displays so there is something to capture.
///
/// # Errors
///
/// Returns an error when the wake could not be requested, or the platform is unsupported.
pub async fn wake_displays() -> Result<()> {
    tokio::task::spawn_blocking(platform::wake_displays)
        .await
        .map_err(|error| CaptureError::Worker(error.to_string()))?
}

/// Names the display [`RemoteDesktopCapture::start`] would capture for `requested`.
///
/// # Errors
///
/// Returns an error when permission is denied, no display is awake, the requested display is
/// gone, or the platform is unsupported.
pub fn resolve_capture_display(requested: Option<u32>) -> Result<u32> {
    platform::resolve_capture_display(requested)
}

/// Returns the pixel dimensions of a display's active mode.
///
/// # Errors
///
/// Returns an error when the display has no resolvable mode or the platform is
/// unsupported.
pub fn native_display_pixel_size(display_id: Option<u32>) -> Result<(u32, u32)> {
    platform::native_display_pixel_size(display_id)
}

/// Returns a display's position and size in global Quartz points.
///
/// Points, not pixels: this is the coordinate space `CGEvent` moves the cursor
/// in, so it anchors every mapping between a screenshot and a click.
///
/// # Errors
///
/// Returns an error when the display cannot be resolved or the platform is
/// unsupported.
pub fn display_point_bounds(display_id: Option<u32>) -> Result<DisplayBounds> {
    platform::display_point_bounds(display_id)
}

/// A display's placement in the global Quartz plane, in points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayBounds {
    pub origin_x: f64,
    pub origin_y: f64,
    pub width: f64,
    pub height: f64,
}

/// A decoded screenshot together with the mapping that makes its pixels
/// addressable: without the geometry a caller cannot turn a pixel it can see
/// into a point macOS will click.
#[derive(Clone, Debug, PartialEq)]
pub struct DesktopStill {
    pub display_id: u32,
    pub geometry: DesktopGeometry,
    pub frame: DecodedVideoFrame,
}

/// Longest edge of a still as it is handed to a model, in pixels.
///
/// This is a correctness limit, not a bandwidth one. Anything that carries an
/// image to a model may resize it — the Anthropic API shrinks anything over
/// 1568px on its long edge, and clients routinely shrink further — and a
/// resize the sender cannot see silently invalidates every coordinate read off
/// the picture. Staying at 1024 keeps the delivered image and the coordinate
/// space the same thing, which is the only version of this that cannot drift.
///
/// Text too small to read at this size is what [`crate::DesktopStill`] regions
/// are for: crop, do not enlarge.
pub const STILL_MAX_EDGE: u32 = 1024;

/// Hardware-safe ceiling for continuously decoded screen shares.
pub const SHARE_MAX_WIDTH: u32 = 4096;
pub const SHARE_MAX_HEIGHT: u32 = 2304;

/// The largest frame the still encoder will accept, in pixels.
///
/// Well above [`STILL_MAX_EDGE`] because reading a region means grabbing the
/// display at its native scale first and cutting the region out of that; the
/// full-size grab never reaches a model.
pub const NATIVE_MAX_EDGE: u32 = 8192;

/// A still is only useful once `ScreenCaptureKit` has delivered real content;
/// the first frame after a stream starts can predate the current screen.
const STILL_WARMUP_FRAMES: u32 = 2;
const STILL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

/// Captures one frame of a display and decodes it to packed BGRA.
///
/// Starts a short-lived capture, waits for the encoder to produce settled
/// keyframes, and tears the session down again, so nothing keeps the screen
/// recording indicator lit between screenshots.
///
/// # Errors
///
/// Returns an error when permission is denied, no display is awake, the
/// capture or decode fails, or no frame arrives before the timeout.
pub async fn capture_still(display_id: Option<u32>, max_edge: u32) -> Result<DesktopStill> {
    tokio::task::spawn_blocking(move || capture_still_blocking(display_id, max_edge))
        .await
        .map_err(|error| CaptureError::Worker(error.to_string()))?
}

/// The mapping [`capture_still`] will use, without taking a picture.
///
/// Callers that act on coordinates need the mapping even when no screenshot
/// was taken this turn; computing it from the display's own geometry keeps
/// clicking possible without lighting the recording indicator.
///
/// # Errors
///
/// Returns an error when the display cannot be resolved or reports empty
/// bounds.
pub fn still_geometry(display_id: Option<u32>, max_edge: u32) -> Result<DesktopGeometry> {
    let selected = resolve_capture_display(display_id)?;
    let bounds = display_point_bounds(Some(selected))?;
    let (width, height) = still_output_size(bounds.width, bounds.height, max_edge);
    DesktopGeometry::new(
        bounds.origin_x,
        bounds.origin_y,
        bounds.width,
        bounds.height,
        width,
        height,
    )
    .ok_or_else(|| CaptureError::Capture("selected display has invalid bounds".to_owned()))
}

fn capture_still_blocking(display_id: Option<u32>, max_edge: u32) -> Result<DesktopStill> {
    let selected = resolve_capture_display(display_id)?;
    let requested = still_geometry(Some(selected), max_edge)?;
    let (width, height) = requested.output_size();

    let (mut capture, stream) =
        RemoteDesktopCapture::start_blocking(&CaptureConfig::still(Some(selected), width, height))?;
    let result = drain_still(stream);
    let _ = capture.stop_blocking();
    let frame = result?;

    // The encoder may align dimensions, so the frame that came back — not the
    // one that was asked for — defines the coordinate space.
    let geometry = requested
        .with_output_size(frame.width, frame.height)
        .ok_or_else(|| CaptureError::Capture("decoded still had an empty size".to_owned()))?;
    Ok(DesktopStill {
        display_id: selected,
        geometry,
        frame,
    })
}

fn drain_still(stream: CaptureStream) -> Result<DecodedVideoFrame> {
    let handle = tokio::runtime::Handle::try_current()
        .map_err(|error| CaptureError::Worker(error.to_string()))?;
    let mut receiver = stream.into_receiver();
    let mut decoder = VideoDecoder::new();
    let mut latest: Option<DecodedVideoFrame> = None;
    let mut decoded = 0;
    let deadline = std::time::Instant::now() + STILL_TIMEOUT;

    while decoded < STILL_WARMUP_FRAMES {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let Ok(Some(event)) =
            handle.block_on(async { tokio::time::timeout(remaining, receiver.recv()).await })
        else {
            break;
        };
        match event {
            CaptureEvent::VideoConfig(config) => {
                decoder.configure(config.codec, &config.parameter_sets)?;
            }
            CaptureEvent::Frame(frame) => {
                if let Some(frame) = decoder.decode(&frame)? {
                    latest = Some(frame);
                    decoded += 1;
                }
            }
            CaptureEvent::Error(error) => return Err(error),
            CaptureEvent::Stopped => break,
            CaptureEvent::CursorPosition { .. } => {}
        }
    }
    latest.ok_or_else(|| CaptureError::Capture("no screen frame arrived in time".to_owned()))
}

/// Sizes a still: oversample a Retina panel so small text survives, then cap
/// the long edge and round to the even dimensions H.264 requires.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn still_output_size(points_width: f64, points_height: f64, max_edge: u32) -> (u32, u32) {
    let width = (points_width * 2.0).max(2.0);
    let height = (points_height * 2.0).max(2.0);
    let capped = max_edge.clamp(2, NATIVE_MAX_EDGE);
    let max_edge = f64::from(capped);
    let shrink = (max_edge / width).min(max_edge / height).min(1.0);
    even_cap(
        (width * shrink).round() as u32,
        (height * shrink).round() as u32,
        capped,
        capped,
    )
}

pub use app_windows::{
    AppWindow, RunningApp, RunningAppsSnapshot, StagedWindow, list_running_apps,
    refit_staged_window, restore_staged_window, stage_window_on_display,
};
pub use decode::{DecodedVideoFrame, VideoDecoder, annex_b_to_avcc};
pub use desktop_coordinates::DesktopGeometry;
pub use display_mirror::{
    mirror_display, mirror_target_display, mirrored_display, unmirror_display,
};
pub use pixels::PixelFrame;
pub use virtual_display::{VirtualDisplay, VirtualDisplaySpec, virtual_displays_supported};

pub type Result<T> = std::result::Result<T, CaptureError>;

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum CaptureError {
    #[error("remote desktop capture is unsupported on this platform")]
    Unsupported,
    #[error("screen-recording permission is denied")]
    PermissionDenied,
    #[error("invalid capture configuration: {0}")]
    InvalidConfiguration(String),
    #[error("no displays are available")]
    NoDisplays,
    #[error("display-asleep: open the Mac lid or connect an external display, then retry")]
    DisplayAsleep,
    #[error("display {0} was not found")]
    DisplayNotFound(u32),
    #[error("ScreenCaptureKit failed: {0}")]
    Capture(String),
    #[error("VideoToolbox failed: {0}")]
    Encode(String),
    #[error("captured frame did not contain an IOSurface-backed pixel buffer")]
    MissingPixelBuffer,
    #[error("capture worker failed: {0}")]
    Worker(String),
}

impl CaptureError {
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::PermissionDenied => "permission_denied",
            Self::InvalidConfiguration(_) => "invalid_configuration",
            Self::NoDisplays => "no_displays",
            Self::DisplayAsleep => "display_asleep",
            Self::DisplayNotFound(_) => "display_not_found",
            Self::Capture(_) => "capture",
            Self::Encode(_) => "encode",
            Self::MissingPixelBuffer => "missing_pixel_buffer",
            Self::Worker(_) => "worker",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid() {
        CaptureConfig::default().validate().expect("valid defaults");
    }

    #[test]
    fn preview_and_share_configs_are_valid() {
        CaptureConfig::preview(None)
            .validate()
            .expect("valid preview");
        CaptureConfig::share(None, 2560, 1440)
            .validate()
            .expect("valid share");
        let share = CaptureConfig::share(None, 2560, 1440);
        assert_eq!((share.width, share.height), (2560, 1440));
        assert_eq!(share.fps, 30);

        let huge = CaptureConfig::share(None, 20_000, 11_250);
        assert!(huge.width <= SHARE_MAX_WIDTH && huge.height <= SHARE_MAX_HEIGHT);
        assert_eq!(huge.width % 2, 0);
        assert_eq!(huge.height % 2, 0);
        assert_eq!(huge.bitrate, 10_000_000);

        let promoted =
            CaptureConfig::share_quality(None, 5120, 2880, SHARE_MAX_WIDTH, SHARE_MAX_HEIGHT, 60);
        assert_eq!(
            (promoted.width, promoted.height, promoted.fps),
            (4096, 2304, 60)
        );
        assert_eq!(promoted.bitrate, 18_000_000);
    }

    #[test]
    fn share_bitrate_scales_with_pixels_and_clamps() {
        // 1080p30 lands on the historical 6 Mbps starting point.
        assert_eq!(share_bitrate(1920, 1080, 30), 6_220_800);
        // Tiny shares hold the floor; 5K60 hits the ceiling.
        assert_eq!(share_bitrate(640, 360, 30), 2_000_000);
        assert_eq!(share_bitrate(5120, 2880, 60), 30_000_000);
    }

    #[test]
    fn invalid_configs_are_rejected_before_platform_calls() {
        for config in [
            CaptureConfig {
                width: 0,
                ..CaptureConfig::default()
            },
            CaptureConfig {
                width: 1919,
                ..CaptureConfig::default()
            },
            CaptureConfig {
                fps: 0,
                ..CaptureConfig::default()
            },
            CaptureConfig {
                bitrate: 0,
                ..CaptureConfig::default()
            },
            CaptureConfig {
                keyframe_interval: 0,
                ..CaptureConfig::default()
            },
            CaptureConfig {
                channel_capacity: 0,
                ..CaptureConfig::default()
            },
        ] {
            assert!(matches!(
                config.validate(),
                Err(CaptureError::InvalidConfiguration(_))
            ));
        }
    }
}
