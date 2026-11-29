use std::{
    fmt,
    future::Future,
    mem::ManuallyDrop,
    pin::Pin,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use apple_cf::{
    cf::{CFArray, CFData, CFDictionary, CFNumber, CFString, CFType},
    cm::CMTime,
    cv::CVPixelBuffer,
    iosurface::{IOSurface, PlaneProperties},
};
use core_graphics::{
    access::ScreenCaptureAccess,
    display::CGDisplay,
    event::CGEvent,
    event_source::{CGEventSource, CGEventSourceStateID},
};
use futures::{StreamExt, stream::FuturesOrdered};
use screencapturekit::{
    cm::{CMSampleBuffer, CMSampleBufferExt, CMSampleBufferSCExt, SCFrameStatus},
    prelude::{
        ErrorHandler, PixelFormat, SCContentFilter, SCShareableContent, SCStream,
        SCStreamConfiguration, SCStreamOutputType,
    },
};
use tokio::sync::{mpsc, watch};
use tokio::{task::JoinHandle, time::MissedTickBehavior};
use tracing::debug;
use videotoolbox::{
    PixelTransferSession, VTError,
    compression::{CompressionSession, ProfileLevel},
    session::Codec,
};

use super::desktop_coordinates::DesktopGeometry;
pub(super) use super::macos_app_windows::{
    list_running_apps, refit_staged_window, restore_staged_window, stage_window_on_display,
};
pub(super) use super::macos_display_mirror::{
    mirror_display, mirror_target_display, mirrored_display, unmirror_display,
};
pub(super) use super::macos_virtual_display::{PlatformVirtualDisplay, virtual_displays_supported};
use super::pixels::PixelFrame;
use super::{VideoCodec, VideoConfig};

use super::{
    CaptureConfig, CaptureError, CaptureEvent, DisplayBounds, DisplayInfo, EncodedVideoFrame,
    Result, ScreenCapturePermission,
};

/// Absolute so the wake does not depend on the `PATH` the Client was launched with.
const CAFFEINATE: &str = "/usr/bin/caffeinate";

const NAL_LENGTH_SIZE: usize = 4;
const NAL_START_CODE: [u8; 4] = [0, 0, 0, 1];
/// Soft-skip incomplete / empty samples this many times before failing the session.
const MAX_UNUSABLE_FRAMES: u32 = 30;
const PIXEL_FORMAT_BGRA: u32 = u32::from_be_bytes(*b"BGRA");
const PIXEL_FORMAT_420V: u32 = u32::from_be_bytes(*b"420v");
const PIXEL_FORMAT_420F: u32 = u32::from_be_bytes(*b"420f");
const CURSOR_SAMPLE_INTERVAL: std::time::Duration = std::time::Duration::from_nanos(16_666_667);
/// Captured frames allowed inside `VideoToolbox` at once, and the most frames
/// the encoder may hold before it must emit one. Two keeps the hardware
/// pipeline busy (frame N+1 is submitted while N encodes), which is what lifts
/// throughput from one-per-encode-latency to the media engine's real rate,
/// while capping the encoder's share of glass-to-glass latency at two frames.
const MAX_FRAMES_IN_FLIGHT: usize = 2;

pub(super) struct PlatformCapture {
    stream: SCStream,
    sender: mpsc::Sender<CaptureEvent>,
    /// Control path to the encoder thread. Dropping it (with the capture) is
    /// what ends that thread.
    encoder: mpsc::UnboundedSender<EncoderCommand>,
    dropped_frames: Arc<AtomicU64>,
    cursor_task: JoinHandle<()>,
}

enum EncoderCommand {
    SetBitrate(u32),
    ForceKeyframe,
}

impl fmt::Debug for PlatformCapture {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PlatformCapture")
            .field(
                "dropped_frames",
                &self.dropped_frames.load(Ordering::Relaxed),
            )
            .finish_non_exhaustive()
    }
}

impl PlatformCapture {
    /// Retunes the live encoder. Applied by the encoder thread before its next
    /// submission; a rejected property is logged there rather than surfaced,
    /// since the stream keeps running at the previous rate either way.
    pub(super) fn set_bitrate(&self, bitrate_bps: u32) -> Result<()> {
        self.encoder
            .send(EncoderCommand::SetBitrate(bitrate_bps))
            .map_err(|_| CaptureError::Capture("desktop capture encoder has stopped".to_owned()))
    }

    pub(super) fn force_keyframe(&self) -> Result<()> {
        self.encoder
            .send(EncoderCommand::ForceKeyframe)
            .map_err(|_| CaptureError::Capture("desktop capture encoder has stopped".to_owned()))
    }

    pub(super) fn take_dropped_frames(&self) -> u64 {
        self.dropped_frames.swap(0, Ordering::AcqRel)
    }

    pub(super) fn stop(self) -> Result<()> {
        self.cursor_task.abort();
        let result = self
            .stream
            .stop_capture()
            .map_err(|error| CaptureError::Capture(error.to_string()));
        let _ = self.sender.try_send(CaptureEvent::Stopped);
        // `self.encoder` drops here, closing the command channel; the encoder
        // thread sees that and exits after the frames already in flight.
        result
    }
}

pub(super) fn preflight_permission() -> ScreenCapturePermission {
    if ScreenCaptureAccess.preflight() {
        ScreenCapturePermission::Granted
    } else {
        ScreenCapturePermission::Denied
    }
}

pub(super) fn request_permission() -> ScreenCapturePermission {
    if ScreenCaptureAccess.request() {
        ScreenCapturePermission::Granted
    } else {
        ScreenCapturePermission::Denied
    }
}

pub(super) fn provoke_permission_entry() -> Result<usize> {
    let content = SCShareableContent::get().map_err(map_capture_error)?;
    Ok(content.displays().len())
}

pub(super) fn available_displays() -> Result<Vec<DisplayInfo>> {
    ensure_permission()?;
    let content = SCShareableContent::get().map_err(map_capture_error)?;
    let default_id = CGDisplay::main().id;
    let displays = content
        .displays()
        .into_iter()
        .map(|display| DisplayInfo {
            id: display.display_id(),
            width: display.width(),
            height: display.height(),
            is_default: display.display_id() == default_id,
        })
        .collect::<Vec<_>>();
    if displays.is_empty() {
        Err(CaptureError::NoDisplays)
    } else {
        Ok(displays)
    }
}

/// Nudges sleeping displays awake, the way touching the keyboard would.
///
/// `caffeinate -u` declares local user activity through `IOKit`, which is the supported way to wake
/// a panel without synthesising input. It cannot open a shut lid, so a clamshell Mac with nothing
/// plugged in stays dark and the caller's next capture attempt fails as before.
pub(super) fn wake_displays() -> Result<()> {
    let status = Command::new(CAFFEINATE)
        .args(["-u", "-t", "1"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|error| CaptureError::Capture(format!("could not run caffeinate: {error}")))?;
    if status.success() {
        Ok(())
    } else {
        Err(CaptureError::Capture(format!(
            "caffeinate exited with {status}"
        )))
    }
}

/// Returns true when CoreGraphics reports the display as online and not asleep.
pub(super) fn display_is_capturable(display_id: u32) -> bool {
    let display = CGDisplay::new(display_id);
    display.is_online() && !display.is_asleep()
}

/// Picks a capture target: requested (if awake) → main (if awake) → first awake
/// candidate. Fails with [`CaptureError::DisplayAsleep`] when none are usable.
pub(crate) fn select_capture_display_id(
    requested: Option<u32>,
    main_id: u32,
    candidates: &[u32],
    is_capturable: impl Fn(u32) -> bool,
) -> Result<u32> {
    if candidates.is_empty() {
        return Err(CaptureError::NoDisplays);
    }
    if let Some(id) = requested {
        if !candidates.contains(&id) {
            return Err(CaptureError::DisplayNotFound(id));
        }
        if is_capturable(id) {
            return Ok(id);
        }
        // Requested panel is shareable but asleep — try another awake display.
    }
    if candidates.contains(&main_id) && is_capturable(main_id) {
        return Ok(main_id);
    }
    if let Some(id) = candidates.iter().copied().find(|id| is_capturable(*id)) {
        return Ok(id);
    }
    Err(CaptureError::DisplayAsleep)
}

/// Answers the same question [`start`] does — which display would be captured — without
/// starting anything, so a caller can name the display it is about to send.
pub(super) fn resolve_capture_display(requested: Option<u32>) -> Result<u32> {
    ensure_permission()?;
    let content = SCShareableContent::get().map_err(map_capture_error)?;
    let candidates = content
        .displays()
        .iter()
        .map(screencapturekit::shareable_content::SCDisplay::display_id)
        .collect::<Vec<_>>();
    select_capture_display_id(
        requested,
        CGDisplay::main().id,
        &candidates,
        display_is_capturable,
    )
}

/// Pixel dimensions of the display's active mode (its rendered framebuffer,
/// e.g. 2x the point size on Retina). `None` selects the main display.
pub(super) fn native_display_pixel_size(display_id: Option<u32>) -> Result<(u32, u32)> {
    let display = CGDisplay::new(display_id.unwrap_or_else(|| CGDisplay::main().id));
    let mode = display.display_mode().ok_or_else(|| {
        CaptureError::Capture("selected display has no active display mode".to_owned())
    })?;
    let width = u32::try_from(mode.pixel_width())
        .map_err(|_| CaptureError::Capture("display pixel width does not fit in u32".to_owned()))?;
    let height = u32::try_from(mode.pixel_height()).map_err(|_| {
        CaptureError::Capture("display pixel height does not fit in u32".to_owned())
    })?;
    if width == 0 || height == 0 {
        return Err(CaptureError::Capture(
            "selected display reported an empty pixel size".to_owned(),
        ));
    }
    Ok((width, height))
}

/// Placement and size of a display in the global Quartz point plane. `None`
/// selects the main display.
pub(super) fn display_point_bounds(display_id: Option<u32>) -> Result<DisplayBounds> {
    let display = CGDisplay::new(display_id.unwrap_or_else(|| CGDisplay::main().id));
    let bounds = display.bounds();
    if bounds.size.width <= 0.0 || bounds.size.height <= 0.0 {
        return Err(CaptureError::Capture(
            "selected display reported empty bounds".to_owned(),
        ));
    }
    Ok(DisplayBounds {
        origin_x: bounds.origin.x,
        origin_y: bounds.origin.y,
        width: bounds.size.width,
        height: bounds.size.height,
    })
}

pub(super) fn start(
    config: &CaptureConfig,
) -> Result<(
    PlatformCapture,
    mpsc::Receiver<CaptureEvent>,
    watch::Receiver<Option<PixelFrame>>,
)> {
    ensure_permission()?;
    let content = SCShareableContent::get().map_err(map_capture_error)?;
    let displays = content.displays();
    let default_id = CGDisplay::main().id;
    let candidate_ids = displays
        .iter()
        .map(screencapturekit::shareable_content::SCDisplay::display_id)
        .collect::<Vec<_>>();
    let selected_id = select_capture_display_id(
        config.display_id,
        default_id,
        &candidate_ids,
        display_is_capturable,
    )?;
    let display = displays
        .iter()
        .find(|display| display.display_id() == selected_id)
        .ok_or(CaptureError::DisplayNotFound(selected_id))?;
    let display_bounds = CGDisplay::new(selected_id).bounds();
    let geometry = DesktopGeometry::new(
        display_bounds.origin.x,
        display_bounds.origin.y,
        display_bounds.size.width,
        display_bounds.size.height,
        config.width,
        config.height,
    )
    .ok_or_else(|| CaptureError::Capture("selected display has invalid bounds".to_owned()))?;

    let filter = SCContentFilter::create()
        .with_display(display)
        .with_excluding_windows(&[])
        .build();
    let stream_config = SCStreamConfiguration::new()
        .with_width(config.width)
        .with_height(config.height)
        .with_fps(u32::from(config.fps))
        // Full-range NV12: the one format the gpui Metal surface path draws,
        // so same-process viewers can paint the capture buffer with no
        // conversion. VideoToolbox encodes it just as happily as video-range.
        .with_pixel_format(PixelFormat::YCbCr_420f)
        .with_queue_depth(capture_queue_depth(config.channel_capacity))
        .with_shows_cursor(config.shows_cursor)
        .with_scales_to_fit(true)
        .with_preserves_aspect_ratio(true);

    let (sender, receiver) = mpsc::channel(config.channel_capacity);
    let (pixels_tx, pixels_rx) = watch::channel(None);
    let (frames_tx, frames_rx) = watch::channel(None);
    let (commands_tx, commands_rx) = mpsc::unbounded_channel();
    let dropped_frames = Arc::new(AtomicU64::new(0));
    let has_encoded_frame = Arc::new(AtomicBool::new(false));
    // Built here, not on the encoder thread, so an encoder the platform refuses
    // fails `start` synchronously instead of surfacing as a late error event.
    let worker = EncoderWorker::new(
        config,
        sender.clone(),
        frames_rx,
        commands_rx,
        Arc::clone(&dropped_frames),
        Arc::clone(&has_encoded_frame),
    )?;
    let intake = Arc::new(Mutex::new(CaptureIntake {
        frames: frames_tx,
        pixels: pixels_tx,
        sequence: 0,
        unusable_frames: 0,
        has_encoded_frame,
        display_id: selected_id,
    }));

    let delegate_sender = sender.clone();
    let delegate = ErrorHandler::new(move |error| {
        let _ = delegate_sender.blocking_send(CaptureEvent::Error(CaptureError::Capture(
            error.to_string(),
        )));
    });
    let mut stream = SCStream::new_with_delegate(&filter, &stream_config, delegate);

    let handler_sender = sender.clone();
    let handler_intake = Arc::clone(&intake);
    let handler_id = stream.add_output_handler(
        move |sample: CMSampleBuffer, output_type: SCStreamOutputType| {
            if output_type != SCStreamOutputType::Screen {
                return;
            }
            let result = handler_intake
                .lock()
                .map_err(|_| CaptureError::Worker("capture intake mutex was poisoned".to_owned()))
                .and_then(|mut intake| intake.accept(&sample));
            if let Err(error) = result {
                let _ = handler_sender.blocking_send(CaptureEvent::Error(error));
            }
        },
        SCStreamOutputType::Screen,
    );
    if handler_id.is_none() {
        return Err(CaptureError::Capture(
            "failed to register screen output handler".to_owned(),
        ));
    }

    spawn_encoder_thread(worker)?;
    stream.start_capture().map_err(map_capture_error)?;
    let cursor_task = spawn_cursor_sampler(sender.clone(), geometry);
    Ok((
        PlatformCapture {
            stream,
            sender,
            encoder: commands_tx,
            dropped_frames,
            cursor_task,
        },
        receiver,
        pixels_rx,
    ))
}

/// The encoder gets its own thread with a single-threaded runtime: the
/// `VideoToolbox` completion futures are not `Send`, so they cannot move
/// between runtime workers, and nothing here should compete with the engine's
/// runtime for a worker while a share is running.
fn spawn_encoder_thread(worker: EncoderWorker) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| CaptureError::Worker(error.to_string()))?;
    std::thread::Builder::new()
        .name("zeron-screen-encode".into())
        .spawn(move || runtime.block_on(worker.run()))
        .map(drop)
        .map_err(|error| CaptureError::Worker(error.to_string()))
}

fn ensure_permission() -> Result<()> {
    match preflight_permission() {
        ScreenCapturePermission::Granted => Ok(()),
        ScreenCapturePermission::Denied => Err(CaptureError::PermissionDenied),
    }
}

fn map_capture_error(error: screencapturekit::error::SCError) -> CaptureError {
    match error {
        screencapturekit::error::SCError::PermissionDenied(_) => CaptureError::PermissionDenied,
        // NoShareableContent is often a transient/content filter failure, not TCC.
        // Only treat it as permission-denied when preflight also says we lack access.
        screencapturekit::error::SCError::NoShareableContent(message) => {
            if matches!(preflight_permission(), ScreenCapturePermission::Denied) {
                CaptureError::PermissionDenied
            } else {
                CaptureError::Capture(format!("no shareable content: {message}"))
            }
        }
        other => CaptureError::Capture(other.to_string()),
    }
}

fn capture_queue_depth(channel_capacity: usize) -> u32 {
    u32::try_from(channel_capacity.clamp(1, 8)).unwrap_or(8)
}

/// One captured frame on its way from `ScreenCaptureKit` to the encoder thread.
#[derive(Clone)]
struct PendingFrame {
    /// Monotonic within a session, so the encoder can tell how many frames the
    /// latest-wins slot replaced before it got to this one.
    sequence: u64,
    pixel_buffer: CVPixelBuffer,
    presentation_time: Option<(i64, i32)>,
}

/// The `ScreenCaptureKit` side of the pipeline. It runs on SCK's delivery
/// queue and has to hand the sample back quickly: SCK does not queue behind a
/// slow consumer, it skips the next frame. So this only validates the sample,
/// publishes the raw buffer for same-process viewers, and parks the frame in
/// a latest-wins slot for the encoder thread. Encoding used to happen right
/// here, which cost every share whose encode ran longer than a frame interval
/// half its frame rate.
struct CaptureIntake {
    frames: watch::Sender<Option<PendingFrame>>,
    pixels: watch::Sender<Option<PixelFrame>>,
    sequence: u64,
    unusable_frames: u32,
    /// Set by the encoder thread once a frame has gone out, which is what
    /// decides whether a run of unusable samples is fatal.
    has_encoded_frame: Arc<AtomicBool>,
    display_id: u32,
}

impl CaptureIntake {
    fn accept(&mut self, sample: &CMSampleBuffer) -> Result<()> {
        // Idle / blank / suspended SCStream samples often omit IOSurface; Apple
        // only expects encode input for Complete (and sometimes Started).
        if !frame_status_has_content(sample.frame_status()) {
            return Ok(());
        }

        let Some(pixel_buffer) = sample.image_buffer() else {
            return self.soft_skip_unusable("sample had no image buffer");
        };
        if pixel_buffer.width() == 0 || pixel_buffer.height() == 0 {
            return self.soft_skip_unusable("sample had an empty pixel buffer");
        }

        // Same-process viewers paint this buffer directly; the gate on 420f
        // keeps a buffer the Metal surface path cannot draw out of the slot.
        if pixel_buffer.pixel_format() == PIXEL_FORMAT_420F {
            self.pixels
                .send_replace(Some(PixelFrame::new(pixel_buffer.clone())));
        }

        let source_pts = sample.presentation_timestamp();
        let presentation_time = (source_pts.is_valid() && source_pts.timescale > 0)
            .then_some((source_pts.value, source_pts.timescale));
        self.unusable_frames = 0;
        self.sequence = self.sequence.saturating_add(1);
        self.frames.send_replace(Some(PendingFrame {
            sequence: self.sequence,
            pixel_buffer,
            presentation_time,
        }));
        Ok(())
    }

    fn soft_skip_unusable(&mut self, reason: &str) -> Result<()> {
        self.unusable_frames = self.unusable_frames.saturating_add(1);
        if self.unusable_frames == 1 || self.unusable_frames.is_multiple_of(10) {
            debug!(
                count = self.unusable_frames,
                reason, "skipping unusable desktop capture frame"
            );
        }
        escalate_unusable_frame(
            self.unusable_frames,
            self.has_encoded_frame.load(Ordering::Acquire),
            display_is_capturable(self.display_id),
        )
    }
}

/// What the encoder thread needs to know about a frame once `VideoToolbox`
/// hands the encoded picture back.
struct SubmittedFrame {
    sequence: u64,
    /// Fallback timestamp for samples that arrived without a valid one.
    fallback_pts_micros: i128,
    submitted_at: std::time::Instant,
}

/// Interval counters behind the `debug!` line the encoder thread prints every
/// [`ENCODER_STATS_INTERVAL`]. This is the number to read when a share is
/// running below its frame rate: `slot_skipped` says the encoder is the
/// bottleneck, `channel_dropped` says the session task is.
#[derive(Default)]
struct EncoderStats {
    submitted: u64,
    emitted: u64,
    slot_skipped: u64,
    channel_dropped: u64,
    encode_micros_total: u64,
    encode_micros_max: u64,
}

const ENCODER_STATS_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

type EncodeCompletion = (
    SubmittedFrame,
    std::result::Result<apple_cf::cm::CMSampleBuffer, VTError>,
);
type EncodeFuture = Pin<Box<dyn Future<Output = EncodeCompletion>>>;

/// Owns the `VideoToolbox` session on its own thread. Frames come in through
/// the latest-wins slot [`CaptureIntake`] fills and go out through the
/// capture event channel in submission order.
struct EncoderWorker {
    settings: EncoderSettings,
    /// Shared so an in-flight encode future can hold the session while the
    /// worker keeps the right to replace it on a dimension change.
    encoder: Arc<CompressionSession>,
    transfer: PixelTransferSession,
    sender: mpsc::Sender<CaptureEvent>,
    frames: watch::Receiver<Option<PendingFrame>>,
    commands: mpsc::UnboundedReceiver<EncoderCommand>,
    width: u32,
    height: u32,
    /// Frames submitted to the encoder, for fallback timestamps.
    submitted: u64,
    /// Frames emitted to the capture stream; the wire frame id.
    frame_id: u64,
    first_pts_micros: Option<i128>,
    parameter_sets: Vec<Vec<u8>>,
    nal_length_size: usize,
    last_video_config: Option<VideoConfig>,
    /// Consecutive frames the encoder refused or dropped. One is a hiccup the
    /// next frame repairs; a run of them means the session is dead.
    failed_encodes: u32,
    dropped_frames: Arc<AtomicU64>,
    has_encoded_frame: Arc<AtomicBool>,
    last_sequence: u64,
    pending_keyframe: bool,
    stats: EncoderStats,
    stats_since: std::time::Instant,
}

impl EncoderWorker {
    fn new(
        config: &CaptureConfig,
        sender: mpsc::Sender<CaptureEvent>,
        frames: watch::Receiver<Option<PendingFrame>>,
        commands: mpsc::UnboundedReceiver<EncoderCommand>,
        dropped_frames: Arc<AtomicU64>,
        has_encoded_frame: Arc<AtomicBool>,
    ) -> Result<Self> {
        let mut settings = EncoderSettings::from(config);
        let encoder = settings.build(config.width, config.height)?;
        let transfer =
            PixelTransferSession::new().map_err(|error| CaptureError::Encode(error.to_string()))?;
        let _ = transfer.set_real_time(true);
        Ok(Self {
            settings,
            encoder: Arc::new(encoder),
            transfer,
            sender,
            frames,
            commands,
            width: config.width,
            height: config.height,
            submitted: 0,
            frame_id: 0,
            first_pts_micros: None,
            parameter_sets: Vec::new(),
            nal_length_size: NAL_LENGTH_SIZE,
            last_video_config: None,
            failed_encodes: 0,
            dropped_frames,
            has_encoded_frame,
            last_sequence: 0,
            pending_keyframe: false,
            stats: EncoderStats::default(),
            stats_since: std::time::Instant::now(),
        })
    }

    /// Runs until the capture drops its command channel or the encoder fails.
    async fn run(mut self) {
        let mut in_flight: FuturesOrdered<EncodeFuture> = FuturesOrdered::new();
        let outcome = loop {
            tokio::select! {
                biased;
                command = self.commands.recv() => match command {
                    Some(EncoderCommand::SetBitrate(bitrate_bps)) => {
                        match set_encoder_bitrate(&self.encoder, bitrate_bps) {
                            Ok(()) => self.settings.bitrate = bitrate_bps,
                            Err(error) => debug!(%error, bitrate_bps, "encoder rejected bitrate"),
                        }
                    }
                    Some(EncoderCommand::ForceKeyframe) => self.pending_keyframe = true,
                    // The capture is gone; nothing downstream wants the rest.
                    None => break Ok(()),
                },
                Some((frame, result)) = in_flight.next(), if !in_flight.is_empty() => {
                    if let Err(error) = self.complete(frame, result).await {
                        break Err(error);
                    }
                }
                changed = self.frames.changed(), if in_flight.len() < MAX_FRAMES_IN_FLIGHT => {
                    if changed.is_err() {
                        break Ok(());
                    }
                    let Some(frame) = self.frames.borrow_and_update().clone() else {
                        continue;
                    };
                    match self.submit(frame, &mut in_flight).await {
                        Ok(()) => {}
                        Err(error) => break Err(error),
                    }
                }
            }
        };
        if let Err(error) = outcome {
            let _ = self.sender.send(CaptureEvent::Error(error)).await;
        }
    }

    async fn submit(
        &mut self,
        frame: PendingFrame,
        in_flight: &mut FuturesOrdered<EncodeFuture>,
    ) -> Result<()> {
        // Frames the slot replaced while the encoder was busy: real capture
        // pressure, which the ABR reads through `take_dropped_frames`.
        let skipped = frame
            .sequence
            .saturating_sub(self.last_sequence)
            .saturating_sub(1);
        if skipped > 0 {
            self.dropped_frames.fetch_add(skipped, Ordering::Relaxed);
            self.stats.slot_skipped += skipped;
        }
        self.last_sequence = frame.sequence;

        let pixel_buffer = match encoder_pixel_buffer(frame.pixel_buffer, &self.transfer) {
            Ok(pixel_buffer) => pixel_buffer,
            Err(error) => {
                debug!(%error, "skipping frame the encoder cannot take");
                return Ok(());
            }
        };
        let width = u32::try_from(pixel_buffer.width()).map_err(|_| {
            CaptureError::Encode("pixel-buffer width does not fit in u32".to_owned())
        })?;
        let height = u32::try_from(pixel_buffer.height()).map_err(|_| {
            CaptureError::Encode("pixel-buffer height does not fit in u32".to_owned())
        })?;
        if width != self.width || height != self.height {
            // Another size is another encoder. Let the old one finish what it
            // holds so its frames go out before the new parameter sets.
            while let Some((frame, result)) = in_flight.next().await {
                self.complete(frame, result).await?;
            }
            self.encoder = Arc::new(self.settings.build(width, height)?);
            self.width = width;
            self.height = height;
            self.parameter_sets.clear();
            self.nal_length_size = NAL_LENGTH_SIZE;
        }

        let presentation_time = frame.presentation_time.unwrap_or((
            i64::try_from(self.submitted).unwrap_or(i64::MAX),
            i32::from(self.settings.fps),
        ));
        let fallback_pts_micros =
            i128::from(self.submitted) * 1_000_000 / i128::from(self.settings.fps);
        let frame_properties = std::mem::take(&mut self.pending_keyframe)
            .then(force_keyframe_properties)
            .flatten();
        self.submitted = self.submitted.saturating_add(1);
        self.stats.submitted += 1;

        let submitted = SubmittedFrame {
            sequence: frame.sequence,
            fallback_pts_micros,
            submitted_at: std::time::Instant::now(),
        };
        let encoder = Arc::clone(&self.encoder);
        in_flight.push_back(Box::pin(async move {
            let result = encoder
                .encode_frame_async(
                    pixel_buffer,
                    CMTime::new(presentation_time.0, presentation_time.1),
                    CMTime::INVALID,
                    frame_properties,
                )
                .await;
            (submitted, result)
        }));
        Ok(())
    }

    /// Turns one encoder completion into a capture event.
    async fn complete(
        &mut self,
        frame: SubmittedFrame,
        result: std::result::Result<apple_cf::cm::CMSampleBuffer, VTError>,
    ) -> Result<()> {
        let encode_micros =
            u64::try_from(frame.submitted_at.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.stats.encode_micros_total =
            self.stats.encode_micros_total.saturating_add(encode_micros);
        self.stats.encode_micros_max = self.stats.encode_micros_max.max(encode_micros);
        self.log_stats_if_due();
        let sample = match result {
            Ok(sample) => sample,
            Err(error) => return self.note_failed_encode(frame.sequence, &error),
        };
        let Some(block) = sample.data_buffer() else {
            return self.note_failed_encode(frame.sequence, &VTError::EncoderCallback(-1));
        };
        let length = block.data_length();
        if length == 0 {
            return Ok(());
        }
        let data = block.copy_data_bytes(0, length).ok_or_else(|| {
            CaptureError::Encode("encoded frame bytes were unreadable".to_owned())
        })?;
        self.failed_encodes = 0;

        let codec = self.settings.codec;
        let mut parsed = avcc_to_annex_b(&data, self.nal_length_size, codec)?;
        let format_info = (parsed.keyframe || self.parameter_sets.is_empty())
            .then(|| video_format_info(&sample, codec))
            .flatten();
        if let Some(format_info) = format_info {
            if format_info.nal_length_size != self.nal_length_size {
                self.nal_length_size = format_info.nal_length_size;
                parsed = avcc_to_annex_b(&data, self.nal_length_size, codec)?;
            }
            if format_info.parameter_sets != self.parameter_sets {
                self.parameter_sets = format_info.parameter_sets;
            }
        } else if !parsed.parameter_sets.is_empty() && parsed.parameter_sets != self.parameter_sets
        {
            self.parameter_sets.clone_from(&parsed.parameter_sets);
        }
        self.send_config_if_changed().await?;

        let pts = sample.presentation_timestamp();
        let pts_absolute =
            timestamp_micros((pts.value, pts.timescale)).unwrap_or(frame.fallback_pts_micros);
        let first_pts = *self.first_pts_micros.get_or_insert(pts_absolute);
        let relative_pts = pts_absolute.saturating_sub(first_pts).max(0);
        let pts_micros = u64::try_from(relative_pts).unwrap_or(u64::MAX);
        let encoded = EncodedVideoFrame {
            frame_id: self.frame_id,
            pts_micros,
            keyframe: parsed.keyframe,
            data: parsed.data.into(),
        };
        self.frame_id = self.frame_id.saturating_add(1);
        self.has_encoded_frame.store(true, Ordering::Release);
        self.stats.emitted += 1;

        if matches!(
            self.sender.try_send(CaptureEvent::Frame(encoded)),
            Err(mpsc::error::TrySendError::Full(_))
        ) {
            self.dropped_frames.fetch_add(1, Ordering::Relaxed);
            self.stats.channel_dropped += 1;
        }
        Ok(())
    }

    fn log_stats_if_due(&mut self) {
        if self.stats_since.elapsed() < ENCODER_STATS_INTERVAL {
            return;
        }
        let stats = std::mem::take(&mut self.stats);
        let completed = stats.emitted.max(1);
        debug!(
            codec = ?self.settings.codec,
            width = self.width,
            height = self.height,
            submitted = stats.submitted,
            emitted = stats.emitted,
            slot_skipped = stats.slot_skipped,
            channel_dropped = stats.channel_dropped,
            encode_ms_avg = stats.encode_micros_total / completed / 1_000,
            encode_ms_max = stats.encode_micros_max / 1_000,
            "screen encoder stats"
        );
        self.stats_since = std::time::Instant::now();
    }

    fn note_failed_encode(&mut self, sequence: u64, error: &VTError) -> Result<()> {
        self.failed_encodes = self.failed_encodes.saturating_add(1);
        self.dropped_frames.fetch_add(1, Ordering::Relaxed);
        debug!(
            %error,
            sequence,
            consecutive = self.failed_encodes,
            "encoder did not return a frame"
        );
        if self.failed_encodes >= MAX_UNUSABLE_FRAMES {
            return Err(CaptureError::Encode(format!(
                "encoder failed {} frames in a row: {error}",
                self.failed_encodes
            )));
        }
        Ok(())
    }

    fn video_config(&self) -> VideoConfig {
        VideoConfig {
            codec: self.settings.codec,
            width: self.width,
            height: self.height,
            fps: self.settings.fps,
            parameter_sets: self.parameter_sets.clone(),
        }
    }

    async fn send_config_if_changed(&mut self) -> Result<()> {
        let config = self.video_config();
        if self.last_video_config.as_ref() == Some(&config) {
            return Ok(());
        }
        self.sender
            .send(CaptureEvent::VideoConfig(config.clone()))
            .await
            .map_err(|error| CaptureError::Worker(error.to_string()))?;
        self.last_video_config = Some(config);
        Ok(())
    }
}

/// Per-frame encode options asking `VideoToolbox` for an IDR, so a viewer that
/// just attached gets a decodable picture now rather than at the next
/// scheduled keyframe. `None` only if `CoreFoundation` cannot hand out its
/// boolean singleton, in which case the scheduled keyframe still arrives.
fn force_keyframe_properties() -> Option<CFDictionary> {
    use videotoolbox::ffi;
    // SAFETY: `kCFBooleanTrue` is a valid, immortal CF object; wrapping it
    // +1 retained is exactly what `from_raw_retained` documents.
    let yes = unsafe { CFType::from_raw_retained(ffi::kCFBooleanTrue.cast_mut().cast()) }?;
    // SAFETY: the framework's own key constant, likewise immortal.
    let key = unsafe {
        CFType::from_raw_retained(ffi::kVTEncodeFrameOptionKey_ForceKeyFrame.cast_mut().cast())
    }?;
    Some(CFDictionary::from_pairs(&[(&key, &yes)]))
}

/// Decides whether soft-skipped frames should end the session.
///
/// Awake displays keep the historical behaviour: escalate only before the first
/// encoded frame. Asleep displays escalate after the budget so closed-lid
/// streams fail with [`CaptureError::DisplayAsleep`] instead of freezing.
pub(crate) fn escalate_unusable_frame(
    unusable_frames: u32,
    has_encoded_frame: bool,
    display_capturable: bool,
) -> Result<()> {
    if !display_capturable {
        if unusable_frames >= MAX_UNUSABLE_FRAMES {
            return Err(CaptureError::DisplayAsleep);
        }
        return Ok(());
    }
    if has_encoded_frame {
        return Ok(());
    }
    if unusable_frames >= MAX_UNUSABLE_FRAMES {
        return Err(CaptureError::MissingPixelBuffer);
    }
    Ok(())
}

fn frame_status_has_content(status: Option<SCFrameStatus>) -> bool {
    match status {
        Some(status) => status.has_content(),
        // Older attachments / missing status: attempt encode and soft-fail if needed.
        None => true,
    }
}

/// The hardware encoder wants `IOSurface`-backed input. `ScreenCaptureKit`
/// always delivers that, so this is a pass-through in practice; anything else
/// (tests, other producers) is copied into a backed buffer first.
fn encoder_pixel_buffer(
    pixel_buffer: CVPixelBuffer,
    transfer: &PixelTransferSession,
) -> Result<CVPixelBuffer> {
    if pixel_buffer.io_surface().is_some() {
        return Ok(pixel_buffer);
    }
    ensure_iosurface_backed(&pixel_buffer, transfer)
}

fn ensure_iosurface_backed(
    source: &CVPixelBuffer,
    transfer: &PixelTransferSession,
) -> Result<CVPixelBuffer> {
    let width = source.width();
    let height = source.height();
    if width == 0 || height == 0 {
        return Err(CaptureError::MissingPixelBuffer);
    }
    let pixel_format = match source.pixel_format() {
        PIXEL_FORMAT_420V | PIXEL_FORMAT_420F | PIXEL_FORMAT_BGRA => source.pixel_format(),
        _ => PIXEL_FORMAT_BGRA,
    };
    let destination = create_iosurface_pixel_buffer(width, height, pixel_format)?;
    transfer
        .transfer(source, &destination)
        .map_err(|error| CaptureError::Encode(format!("pixel transfer failed: {error}")))?;
    if destination.io_surface().is_none() {
        return Err(CaptureError::MissingPixelBuffer);
    }
    Ok(destination)
}

fn create_iosurface_pixel_buffer(
    width: usize,
    height: usize,
    pixel_format: u32,
) -> Result<CVPixelBuffer> {
    let surface = match pixel_format {
        PIXEL_FORMAT_420V | PIXEL_FORMAT_420F => create_420_iosurface(width, height, pixel_format)?,
        _ => IOSurface::create(width, height, PIXEL_FORMAT_BGRA, 4).ok_or_else(|| {
            CaptureError::Encode("failed to allocate IOSurface for BGRA conversion".to_owned())
        })?,
    };
    CVPixelBuffer::create_with_io_surface(&surface).map_err(|status| {
        CaptureError::Encode(format!("CVPixelBufferCreateWithIOSurface failed: {status}"))
    })
}

fn create_420_iosurface(width: usize, height: usize, pixel_format: u32) -> Result<IOSurface> {
    let plane0_bpr = (width + 15) & !15;
    let plane1_bpr = (width + 15) & !15;
    let plane0_size = plane0_bpr * height;
    let plane1_size = plane1_bpr * (height / 2).max(1);
    let planes = [
        PlaneProperties {
            width,
            height,
            bytes_per_row: plane0_bpr,
            bytes_per_element: 1,
            offset: 0,
            size: plane0_size,
        },
        PlaneProperties {
            width: width / 2,
            height: (height / 2).max(1),
            bytes_per_row: plane1_bpr,
            bytes_per_element: 2,
            offset: plane0_size,
            size: plane1_size,
        },
    ];
    IOSurface::create_with_properties(
        width,
        height,
        pixel_format,
        1,
        plane0_bpr,
        plane0_size + plane1_size,
        Some(&planes),
    )
    .ok_or_else(|| {
        CaptureError::Encode("failed to allocate IOSurface for YUV conversion".to_owned())
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CursorSample {
    x: u32,
    y: u32,
    visible: bool,
}

impl CursorSample {
    const fn hidden() -> Self {
        Self {
            x: 0,
            y: 0,
            visible: false,
        }
    }

    const fn visible(x: u32, y: u32) -> Self {
        Self {
            x,
            y,
            visible: true,
        }
    }
}

fn spawn_cursor_sampler(
    sender: mpsc::Sender<CaptureEvent>,
    geometry: DesktopGeometry,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(CURSOR_SAMPLE_INTERVAL);
        interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut last_cursor = None;
        loop {
            interval.tick().await;
            let cursor = global_cursor_position()
                .and_then(|(x, y)| geometry.display_to_output(x, y))
                .map_or(CursorSample::hidden(), |(x, y)| {
                    CursorSample::visible(framebuffer_coordinate(x), framebuffer_coordinate(y))
                });
            if last_cursor == Some(cursor) {
                continue;
            }
            match sender.try_send(CaptureEvent::CursorPosition {
                x: cursor.x,
                y: cursor.y,
                visible: cursor.visible,
            }) {
                Ok(()) => last_cursor = Some(cursor),
                Err(mpsc::error::TrySendError::Full(_)) => {}
                Err(mpsc::error::TrySendError::Closed(_)) => break,
            }
        }
    })
}

fn global_cursor_position() -> Option<(f64, f64)> {
    let source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState).ok()?;
    let event = CGEvent::new(source).ok()?;
    let point = event.location();
    Some((point.x, point.y))
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn framebuffer_coordinate(value: f64) -> u32 {
    value.round() as u32
}

#[derive(Clone, Copy)]
struct EncoderSettings {
    fps: u16,
    bitrate: u32,
    keyframe_interval: u32,
    /// The codec the pipeline is actually producing. Starts as the config's
    /// preference and downgrades to H.264 when an HEVC session cannot be
    /// built, so `video_config` always reports the truth.
    codec: VideoCodec,
}

impl EncoderSettings {
    /// Builds a session for the preferred codec, downgrading HEVC to H.264
    /// when the hardware or OS refuses the session. Screen content compresses
    /// noticeably better under HEVC at the same bitrate, but H.264 High
    /// remains the floor every supported decode target handles.
    fn build(&mut self, width: u32, height: u32) -> Result<CompressionSession> {
        if self.codec == VideoCodec::Hevc {
            match self.build_session(width, height, VideoCodec::Hevc) {
                Ok(encoder) => return Ok(encoder),
                Err(error) => {
                    debug!(%error, "HEVC encoder unavailable; falling back to H.264");
                    self.codec = VideoCodec::H264;
                }
            }
        }
        self.build_session(width, height, VideoCodec::H264)
    }

    fn build_session(
        &self,
        width: u32,
        height: u32,
        codec: VideoCodec,
    ) -> Result<CompressionSession> {
        let width = i32::try_from(width)
            .map_err(|_| CaptureError::Encode("width does not fit in i32".to_owned()))?;
        let height = i32::try_from(height)
            .map_err(|_| CaptureError::Encode("height does not fit in i32".to_owned()))?;
        let bitrate = i32::try_from(self.bitrate)
            .map_err(|_| CaptureError::Encode("bitrate does not fit in i32".to_owned()))?;
        let keyframe_interval = i32::try_from(self.keyframe_interval).map_err(|_| {
            CaptureError::Encode("keyframe interval does not fit in i32".to_owned())
        })?;
        // H.264 uses High profile: screen content is dominated by text and
        // flat regions where High's 8x8 transforms and CABAC entropy coding
        // recover noticeably more detail per bit than Constrained Baseline.
        let (vt_codec, profile_level) = match codec {
            VideoCodec::H264 => (Codec::H264, ProfileLevel::H264HighAutoLevel),
            VideoCodec::Hevc => (Codec::HEVC, ProfileLevel::HEVCMainAutoLevel),
        };
        let encoder = CompressionSession::builder(width, height, vt_codec)
            .with_real_time(true)
            .with_allow_frame_reordering(false)
            .with_average_bit_rate(bitrate)
            .with_expected_frame_rate(f64::from(self.fps))
            .with_max_keyframe_interval(keyframe_interval)
            .with_profile_level(profile_level)
            .build()
            .map_err(|error| CaptureError::Encode(error.to_string()))?;
        set_encoder_bitrate(&encoder, self.bitrate)?;
        if codec == VideoCodec::H264 {
            request_cabac_entropy(&encoder);
        }
        request_frame_delay_budget(&encoder);
        Ok(encoder)
    }
}

/// Best-effort CABAC request. High profile permits CABAC and Apple hardware
/// encoders accept it in real-time mode, but entropy mode remains a quality
/// optimisation: if a future encoder rejects the property the session keeps
/// its default entropy coding rather than failing capture.
fn request_cabac_entropy(encoder: &CompressionSession) {
    let key = CFString::new("H264EntropyMode");
    let value = CFString::new("CABAC");
    let properties = CFDictionary::from_pairs(&[(&key, &value)]);
    if let Err(error) = encoder.set_properties(&properties) {
        debug!(%error, "encoder rejected CABAC entropy mode; keeping its default");
    }
}

/// Bounds encoder-side buffering to the frames the worker keeps in flight.
/// `VideoToolbox` may then pipeline that many frames (the throughput win) but
/// must emit frame N before accepting N + `MAX_FRAMES_IN_FLIGHT`, so encoder
/// latency stays bounded. Real low-latency rate control
/// (`kVTVideoEncoderSpecification_EnableLowLatencyRateControl`) is a session
/// *specification* the `videotoolbox` builder does not expose. Quality
/// priority is left at `VideoToolbox`'s default, like TinySrv; HEVC's
/// compression advantage should buy bandwidth, not be spent on the
/// speed-over-quality shortcut. Best effort: a refusal keeps the session.
fn request_frame_delay_budget(encoder: &CompressionSession) {
    use videotoolbox::ffi;
    let delay = CFNumber::from_i64(MAX_FRAMES_IN_FLIGHT as i64);
    // SAFETY: the key is the documented CFString constant and the value is a
    // live CFNumber owned by `delay` for the duration of the call.
    if let Err(error) = unsafe {
        encoder.set_property(
            ffi::kVTCompressionPropertyKey_MaxFrameDelayCount,
            delay.as_ptr().cast(),
        )
    } {
        debug!(%error, "encoder rejected the max frame delay budget");
    }
}

fn set_encoder_bitrate(encoder: &CompressionSession, bitrate_bps: u32) -> Result<()> {
    let average_key = CFString::new("AverageBitRate");
    let average_value = CFNumber::from_u64(u64::from(bitrate_bps));
    let data_rate_key = CFString::new("DataRateLimits");
    // Permit a one-second burst at twice the target so an IDR is not clipped,
    // while still updating VideoToolbox's rate window with every ABR change.
    let burst_bytes = CFNumber::from_u64(u64::from(bitrate_bps) / 4);
    let burst_seconds = CFNumber::from_u64(1);
    let data_rate_limits = CFArray::from_values(&[&burst_bytes, &burst_seconds]);
    let properties = CFDictionary::from_pairs(&[
        (&average_key, &average_value),
        (&data_rate_key, &data_rate_limits),
    ]);
    encoder
        .set_properties(&properties)
        .map_err(|error| CaptureError::Encode(error.to_string()))
}

impl From<&CaptureConfig> for EncoderSettings {
    fn from(config: &CaptureConfig) -> Self {
        Self {
            fps: config.fps,
            bitrate: config.bitrate,
            keyframe_interval: config.keyframe_interval,
            codec: config.codec,
        }
    }
}

struct VideoFormatInfo {
    parameter_sets: Vec<Vec<u8>>,
    nal_length_size: usize,
}

fn video_format_info(
    sample: &apple_cf::cm::CMSampleBuffer,
    codec: VideoCodec,
) -> Option<VideoFormatInfo> {
    let format_description = sample.format_description()?;
    let (matches_codec, atom) = match codec {
        VideoCodec::H264 => (format_description.is_h264(), "avcC"),
        VideoCodec::Hevc => (format_description.is_hevc(), "hvcC"),
    };
    if !matches_codec {
        return None;
    }
    let extensions_ptr = format_description.extensions()?;
    let extensions = ManuallyDrop::new(CFDictionary::from_raw(extensions_ptr.cast_mut())?);
    let record = record_data_from_extensions(&extensions, atom)?;
    match codec {
        VideoCodec::H264 => parse_avcc_configuration_record(&record),
        VideoCodec::Hevc => parse_hvcc_configuration_record(&record),
    }
}

fn record_data_from_extensions(extensions: &CFDictionary, atom: &str) -> Option<Vec<u8>> {
    let record_key = CFString::new(atom);
    if let Some(data) = extensions
        .get(&record_key)
        .and_then(cf_type_into_data)
        .map(|data| data.to_vec())
    {
        return Some(data);
    }

    let atoms_key = CFString::new("SampleDescriptionExtensionAtoms");
    let atoms = extensions
        .get(&atoms_key)
        .and_then(cf_type_into_dictionary)?;
    atoms
        .get(&record_key)
        .and_then(cf_type_into_data)
        .map(|data| data.to_vec())
}

fn cf_type_into_dictionary(value: CFType) -> Option<CFDictionary> {
    if value.type_id() != CFDictionary::type_id() {
        return None;
    }
    let ptr = value.as_ptr();
    std::mem::forget(value);
    CFDictionary::from_raw(ptr)
}

fn cf_type_into_data(value: CFType) -> Option<CFData> {
    if value.type_id() != CFData::type_id() {
        return None;
    }
    let ptr = value.as_ptr();
    std::mem::forget(value);
    CFData::from_raw(ptr)
}

fn parse_avcc_configuration_record(input: &[u8]) -> Option<VideoFormatInfo> {
    if input.len() < 7 || input[0] != 1 {
        return None;
    }
    let nal_length_size = usize::from((input[4] & 0x03) + 1);
    if !matches!(nal_length_size, 1 | 2 | 4) {
        return None;
    }

    let mut cursor = 6;
    let sequence_count = usize::from(input[5] & 0x1f);
    let mut parameter_sets = Vec::with_capacity(sequence_count.saturating_add(1));
    for _ in 0..sequence_count {
        parameter_sets.push(read_avcc_parameter_set(input, &mut cursor)?);
    }

    let picture_count = usize::from(*input.get(cursor)?);
    cursor = cursor.saturating_add(1);
    for _ in 0..picture_count {
        parameter_sets.push(read_avcc_parameter_set(input, &mut cursor)?);
    }
    if parameter_sets.is_empty() {
        return None;
    }
    Some(VideoFormatInfo {
        parameter_sets,
        nal_length_size,
    })
}

/// Parses an ISO/IEC 14496-15 `HEVCDecoderConfigurationRecord` (the `hvcC`
/// atom): a 22-byte fixed header, then NAL-unit arrays that carry the
/// VPS/SPS/PPS in decode order.
fn parse_hvcc_configuration_record(input: &[u8]) -> Option<VideoFormatInfo> {
    if input.len() < 23 || input[0] != 1 {
        return None;
    }
    let nal_length_size = usize::from((input[21] & 0x03) + 1);
    if !matches!(nal_length_size, 1 | 2 | 4) {
        return None;
    }

    let array_count = usize::from(input[22]);
    let mut cursor: usize = 23;
    let mut parameter_sets = Vec::new();
    for _ in 0..array_count {
        // 1 byte: completeness flag + NAL unit type. The type is implied by
        // each NAL's own header, so only the per-array count matters here.
        cursor = cursor.checked_add(1)?;
        let count_end = cursor.checked_add(2)?;
        let nal_count = usize::from(u16::from_be_bytes(
            input.get(cursor..count_end)?.try_into().ok()?,
        ));
        cursor = count_end;
        for _ in 0..nal_count {
            parameter_sets.push(read_avcc_parameter_set(input, &mut cursor)?);
        }
    }
    if parameter_sets.is_empty() {
        return None;
    }
    Some(VideoFormatInfo {
        parameter_sets,
        nal_length_size,
    })
}

fn read_avcc_parameter_set(input: &[u8], cursor: &mut usize) -> Option<Vec<u8>> {
    let length_end = cursor.checked_add(2)?;
    let length = usize::from(u16::from_be_bytes(
        input.get(*cursor..length_end)?.try_into().ok()?,
    ));
    *cursor = length_end;
    let data_end = cursor.checked_add(length)?;
    let data = input.get(*cursor..data_end)?.to_vec();
    *cursor = data_end;
    (!data.is_empty()).then_some(data)
}

struct ParsedAccessUnit {
    data: Vec<u8>,
    keyframe: bool,
    parameter_sets: Vec<Vec<u8>>,
}

fn avcc_to_annex_b(
    input: &[u8],
    nal_length_size: usize,
    codec: VideoCodec,
) -> Result<ParsedAccessUnit> {
    if !matches!(nal_length_size, 1 | 2 | 4) {
        return Err(CaptureError::Encode(
            "AVCC NAL length size must be 1, 2, or 4".to_owned(),
        ));
    }
    let mut cursor = 0;
    let mut output = Vec::with_capacity(input.len());
    let mut keyframe = false;
    let mut parameter_sets = Vec::new();

    while cursor < input.len() {
        let length_end = cursor.saturating_add(nal_length_size);
        let length_bytes = input
            .get(cursor..length_end)
            .ok_or_else(|| CaptureError::Encode("truncated AVCC NAL length".to_owned()))?;
        let nal_length = length_bytes
            .iter()
            .fold(0_usize, |length, byte| (length << 8) | usize::from(*byte));
        cursor = length_end;
        let nal_end = cursor
            .checked_add(nal_length)
            .ok_or_else(|| CaptureError::Encode("AVCC NAL length overflow".to_owned()))?;
        let nal = input
            .get(cursor..nal_end)
            .filter(|nal| !nal.is_empty())
            .ok_or_else(|| CaptureError::Encode("truncated or empty AVCC NAL".to_owned()))?;
        match codec {
            VideoCodec::H264 => {
                let nal_type = nal[0] & 0x1f;
                keyframe |= nal_type == 5;
                if matches!(nal_type, 7 | 8) {
                    parameter_sets.push(nal.to_vec());
                }
            }
            VideoCodec::Hevc => {
                let nal_type = (nal[0] >> 1) & 0x3f;
                // 16..=21 are the IRAP pictures (BLA/IDR/CRA) a decoder can
                // start from; 32/33/34 are VPS/SPS/PPS.
                keyframe |= (16..=21).contains(&nal_type);
                if (32..=34).contains(&nal_type) {
                    parameter_sets.push(nal.to_vec());
                }
            }
        }
        output.extend_from_slice(&NAL_START_CODE);
        output.extend_from_slice(nal);
        cursor = nal_end;
    }

    if output.is_empty() {
        return Err(CaptureError::Encode(
            "encoded access unit contained no NAL units".to_owned(),
        ));
    }
    Ok(ParsedAccessUnit {
        data: output,
        keyframe,
        parameter_sets,
    })
}

fn timestamp_micros(timestamp: (i64, i32)) -> Option<i128> {
    (timestamp.1 > 0).then(|| i128::from(timestamp.0) * 1_000_000 / i128::from(timestamp.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn avcc(nals: &[&[u8]]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for nal in nals {
            bytes.extend_from_slice(&u32::try_from(nal.len()).expect("small NAL").to_be_bytes());
            bytes.extend_from_slice(nal);
        }
        bytes
    }

    #[test]
    fn converts_avcc_and_detects_idr() {
        let parsed = avcc_to_annex_b(&avcc(&[&[0x06, 1], &[0x65, 2, 3]]), 4, VideoCodec::H264)
            .expect("parse");

        assert!(parsed.keyframe);
        assert_eq!(
            parsed.data,
            [
                NAL_START_CODE.as_slice(),
                &[0x06, 1],
                &NAL_START_CODE,
                &[0x65, 2, 3]
            ]
            .concat()
        );
    }

    #[test]
    fn extracts_parameter_sets_when_present() {
        let sps = [0x67, 0x64, 0, 31];
        let pps = [0x68, 0xee, 0x3c];
        let parsed =
            avcc_to_annex_b(&avcc(&[&sps, &pps, &[0x65, 1]]), 4, VideoCodec::H264).expect("parse");

        assert_eq!(parsed.parameter_sets, vec![sps.to_vec(), pps.to_vec()]);
    }

    #[test]
    fn detects_hevc_irap_and_parameter_sets() {
        // HEVC NAL type lives in bits 1..7 of the first byte.
        let vps = [32 << 1, 1];
        let sps = [33 << 1, 2];
        let pps = [34 << 1, 3];
        let idr = [19 << 1, 9]; // IDR_W_RADL
        let parsed =
            avcc_to_annex_b(&avcc(&[&vps, &sps, &pps, &idr]), 4, VideoCodec::Hevc).expect("parse");

        assert!(parsed.keyframe);
        assert_eq!(
            parsed.parameter_sets,
            vec![vps.to_vec(), sps.to_vec(), pps.to_vec()]
        );

        let trail = [1 << 1, 5]; // TRAIL_R: not an IRAP
        let plain = avcc_to_annex_b(&avcc(&[&trail]), 4, VideoCodec::Hevc).expect("parse");
        assert!(!plain.keyframe);
        assert!(plain.parameter_sets.is_empty());
    }

    #[test]
    fn parses_avcc_decoder_configuration() {
        let record = [
            1, 0x64, 0, 0x1f, 0xff, 0xe1, 0, 4, 0x67, 0x64, 0, 0x1f, 1, 0, 3, 0x68, 0xee, 0x3c,
        ];
        let info = parse_avcc_configuration_record(&record).expect("configuration");

        assert_eq!(info.nal_length_size, 4);
        assert_eq!(
            info.parameter_sets,
            vec![vec![0x67, 0x64, 0, 0x1f], vec![0x68, 0xee, 0x3c]]
        );
    }

    #[test]
    fn parses_hvcc_decoder_configuration() {
        let mut record = vec![1u8];
        record.extend_from_slice(&[0; 20]); // profile/level/flag bytes the parser skips
        record.push(0x03); // lengthSizeMinusOne = 3 → 4-byte NAL lengths
        record.push(3); // three arrays: VPS, SPS, PPS
        for (nal_type, body) in [(32u8, [0xAA]), (33, [0xBB]), (34, [0xCC])] {
            record.push(nal_type); // array header (completeness flag clear)
            record.extend_from_slice(&1u16.to_be_bytes()); // one NAL in the array
            record.extend_from_slice(&2u16.to_be_bytes()); // NAL length
            record.push(nal_type << 1);
            record.extend_from_slice(&body);
        }
        let info = parse_hvcc_configuration_record(&record).expect("configuration");

        assert_eq!(info.nal_length_size, 4);
        assert_eq!(
            info.parameter_sets,
            vec![
                vec![32 << 1, 0xAA],
                vec![33 << 1, 0xBB],
                vec![34 << 1, 0xCC]
            ]
        );
    }

    #[test]
    fn rejects_truncated_avcc() {
        assert!(matches!(
            avcc_to_annex_b(&[0, 0, 0, 4, 0x61], 4, VideoCodec::H264),
            Err(CaptureError::Encode(_))
        ));
        assert!(matches!(
            avcc_to_annex_b(&[0, 0, 0], 4, VideoCodec::H264),
            Err(CaptureError::Encode(_))
        ));
    }

    #[test]
    fn converts_timestamps_without_floating_point() {
        assert_eq!(timestamp_micros((3, 2)), Some(1_500_000));
        assert_eq!(timestamp_micros((1, 0)), None);
    }

    #[test]
    fn contentful_frame_status_is_required_before_encode() {
        assert!(frame_status_has_content(Some(SCFrameStatus::Complete)));
        assert!(frame_status_has_content(Some(SCFrameStatus::Started)));
        assert!(!frame_status_has_content(Some(SCFrameStatus::Idle)));
        assert!(!frame_status_has_content(Some(SCFrameStatus::Blank)));
        assert!(!frame_status_has_content(Some(SCFrameStatus::Suspended)));
        assert!(!frame_status_has_content(Some(SCFrameStatus::Stopped)));
        assert!(frame_status_has_content(None));
    }

    #[test]
    fn soft_skips_unusable_frames_until_budget_exhausted() {
        let (frames, _frames_rx) = watch::channel(None);
        let (pixels, _pixels_rx) = watch::channel(None);
        let mut intake = CaptureIntake {
            frames,
            pixels,
            sequence: 0,
            unusable_frames: 0,
            has_encoded_frame: Arc::new(AtomicBool::new(false)),
            display_id: CGDisplay::main().id,
        };

        for _ in 0..(MAX_UNUSABLE_FRAMES - 1) {
            assert!(intake.soft_skip_unusable("missing surface").is_ok());
        }
        // Awake main display → MissingPixelBuffer; asleep main → DisplayAsleep.
        let error = intake
            .soft_skip_unusable("missing surface")
            .expect_err("budget exhausted");
        assert!(
            matches!(
                error,
                CaptureError::MissingPixelBuffer | CaptureError::DisplayAsleep
            ),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn soft_skips_indefinitely_after_first_encoded_frame_when_awake() {
        assert!(
            escalate_unusable_frame(MAX_UNUSABLE_FRAMES + 50, true, true).is_ok(),
            "awake displays keep soft-skipping after the first frame"
        );
    }

    #[test]
    fn asleep_display_escalates_after_budget_even_with_prior_frames() {
        assert!(escalate_unusable_frame(MAX_UNUSABLE_FRAMES - 1, true, false).is_ok());
        assert!(matches!(
            escalate_unusable_frame(MAX_UNUSABLE_FRAMES, true, false),
            Err(CaptureError::DisplayAsleep)
        ));
    }

    #[test]
    fn selects_awake_external_when_main_is_asleep() {
        let main = 1;
        let external = 2;
        let capturable = |id: u32| id == external;
        assert_eq!(
            select_capture_display_id(None, main, &[main, external], capturable).unwrap(),
            external
        );
        assert_eq!(
            select_capture_display_id(Some(main), main, &[main, external], capturable).unwrap(),
            external
        );
    }

    #[test]
    fn fails_when_all_candidate_displays_are_asleep() {
        assert!(matches!(
            select_capture_display_id(None, 1, &[1, 2], |_| false),
            Err(CaptureError::DisplayAsleep)
        ));
    }

    #[test]
    fn requested_missing_display_is_not_found() {
        assert!(matches!(
            select_capture_display_id(Some(99), 1, &[1], |_| true),
            Err(CaptureError::DisplayNotFound(99))
        ));
    }

    fn test_worker(
        config: &CaptureConfig,
    ) -> (
        EncoderWorker,
        mpsc::Receiver<CaptureEvent>,
        watch::Sender<Option<PendingFrame>>,
        mpsc::UnboundedSender<EncoderCommand>,
    ) {
        let (sender, receiver) = mpsc::channel(64);
        let (frames_tx, frames_rx) = watch::channel(None);
        let (commands_tx, commands_rx) = mpsc::unbounded_channel();
        let worker = EncoderWorker::new(
            config,
            sender,
            frames_rx,
            commands_rx,
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicBool::new(false)),
        )
        .expect("worker");
        (worker, receiver, frames_tx, commands_tx)
    }

    #[test]
    fn live_encoder_accepts_bitrate_updates_without_a_rebuild() {
        let (worker, _events, _frames, _commands) = test_worker(&CaptureConfig::default());
        set_encoder_bitrate(&worker.encoder, 3_500_000).expect("live update");
    }

    /// The whole encoder thread in miniature: frames go in through the
    /// latest-wins slot, come out in order with a config first, a forced
    /// keyframe lands as an IDR, and the thread exits when the capture drops
    /// its command channel.
    #[test]
    fn encoder_worker_pipelines_frames_in_order() {
        let config = CaptureConfig {
            width: 64,
            height: 64,
            fps: 30,
            bitrate: 2_000_000,
            keyframe_interval: 300,
            codec: VideoCodec::H264,
            shows_cursor: false,
            channel_capacity: 64,
            display_id: None,
        };
        let (worker, mut events, frames, commands) = test_worker(&config);
        let buffer =
            create_iosurface_pixel_buffer(64, 64, PIXEL_FORMAT_420V).expect("pixel buffer");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        runtime.block_on(async {
            let feeder = async {
                for sequence in 1..=12_u64 {
                    // Paint so every frame differs; a static picture would let
                    // the encoder emit nothing at all for deltas.
                    {
                        let mut guard = buffer.lock_read_write().expect("lock");
                        let bpr = buffer.bytes_per_row_of_plane(0);
                        if let Some(base) = guard.base_address_of_plane_mut(0) {
                            for row in 0..64usize {
                                let value = (row as u64 * 3 + sequence * 17) as u8;
                                // SAFETY: plane 0 spans 64 rows of `bpr` bytes.
                                unsafe { std::ptr::write_bytes(base.add(row * bpr), value, 64) };
                            }
                        }
                    }
                    if sequence == 8 {
                        commands
                            .send(EncoderCommand::ForceKeyframe)
                            .expect("worker alive");
                    }
                    frames.send_replace(Some(PendingFrame {
                        sequence,
                        pixel_buffer: buffer.clone(),
                        presentation_time: Some((i64::try_from(sequence).unwrap(), 30)),
                    }));
                    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                }
                // Give the last frame time to come back, then end the session
                // the way the capture does.
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                drop(commands);
            };
            tokio::join!(worker.run(), feeder);
        });

        let mut saw_config = false;
        let mut ids = Vec::new();
        let mut keyframes = Vec::new();
        while let Ok(event) = events.try_recv() {
            match event {
                CaptureEvent::VideoConfig(config) => {
                    assert!(!config.parameter_sets.is_empty(), "config carries SPS/PPS");
                    saw_config = ids.is_empty();
                }
                CaptureEvent::Frame(frame) => {
                    if frame.keyframe {
                        keyframes.push(frame.frame_id);
                    }
                    ids.push(frame.frame_id);
                }
                CaptureEvent::Error(error) => panic!("encoder failed: {error}"),
                CaptureEvent::CursorPosition { .. } | CaptureEvent::Stopped => {}
            }
        }
        assert!(saw_config, "the first event must be the video config");
        assert!(
            ids.len() >= 8,
            "most of 12 frames should come out, got {ids:?}"
        );
        assert!(
            ids.windows(2).all(|pair| pair[1] == pair[0] + 1),
            "in order: {ids:?}"
        );
        assert_eq!(keyframes.first(), Some(&0), "first frame is an IDR");
        assert!(
            keyframes.iter().any(|id| *id > 0),
            "the forced keyframe produced a second IDR: {keyframes:?}"
        );
    }

    #[test]
    fn encoder_emits_high_profile_parameter_sets() {
        let mut settings = EncoderSettings {
            fps: 30,
            bitrate: 4_000_000,
            keyframe_interval: 60,
            codec: VideoCodec::H264,
        };
        let encoder = settings.build(640, 360).expect("encoder");
        let buffer =
            create_iosurface_pixel_buffer(640, 360, PIXEL_FORMAT_420V).expect("pixel buffer");
        let surface = buffer.io_surface().expect("IOSurface");

        let mut sps = None;
        for frame in 0..5_i64 {
            let output = encoder.encode(&surface, (frame, 30)).expect("encode");
            if output.data.is_empty() {
                continue;
            }
            if let Some(info) = output
                .cm_sample_buffer()
                .and_then(|sample| video_format_info(sample, VideoCodec::H264))
            {
                sps = info.parameter_sets.into_iter().next();
                break;
            }
        }
        let sps = sps.expect("encoder produced an SPS");
        assert_eq!(sps[0] & 0x1f, 7, "first parameter set must be an SPS");
        assert_eq!(sps[1], 100, "SPS must declare H.264 High profile");
    }

    #[test]
    fn hevc_preference_falls_back_to_a_working_session() {
        let mut settings = EncoderSettings {
            fps: 30,
            bitrate: 4_000_000,
            keyframe_interval: 60,
            codec: VideoCodec::Hevc,
        };
        // Every supported Mac either builds the HEVC session or downgrades;
        // either way the pipeline must come up.
        settings.build(640, 360).expect("encoder");
        assert!(matches!(
            settings.codec,
            VideoCodec::Hevc | VideoCodec::H264
        ));
    }

    #[test]
    fn decoder_rasterizes_encoded_frame() {
        for codec in [VideoCodec::H264, VideoCodec::Hevc] {
            decode_round_trip(codec);
        }
    }

    fn decode_round_trip(preferred: VideoCodec) {
        let mut settings = EncoderSettings {
            fps: 30,
            bitrate: 2_000_000,
            keyframe_interval: 1,
            codec: preferred,
        };
        let encoder = settings.build(64, 64).expect("encoder");
        let codec = settings.codec;
        let buffer =
            create_iosurface_pixel_buffer(64, 64, PIXEL_FORMAT_420V).expect("pixel buffer");
        let surface = buffer.io_surface().expect("IOSurface");
        let mut decoder = crate::VideoDecoder::new();
        let mut decoded = None;
        for frame in 0..16_i64 {
            let output = encoder.encode(&surface, (frame, 30)).expect("encode");
            if output.data.is_empty() {
                continue;
            }
            let parsed = avcc_to_annex_b(&output.data, 4, codec).expect("annex-b");
            if let Some(info) = output
                .cm_sample_buffer()
                .and_then(|sample| video_format_info(sample, codec))
            {
                decoder
                    .configure(codec, &info.parameter_sets)
                    .expect("configure");
            }
            let picture = decoder
                .decode(&crate::EncodedVideoFrame {
                    frame_id: frame as u64,
                    pts_micros: frame as u64 * 33_333,
                    keyframe: parsed.keyframe,
                    data: parsed.data.into(),
                })
                .expect("decode");
            if let Some(picture) = picture {
                decoded = Some(picture);
                break;
            }
        }
        let picture = decoded.expect("decoder produced pixels");
        assert_eq!(picture.width, 64, "codec {codec:?}");
        assert_eq!(picture.height, 64, "codec {codec:?}");
        assert_eq!(picture.bgra.len(), 64 * 64 * 4, "codec {codec:?}");
    }

    #[test]
    fn converts_non_iosurface_pixel_buffer_for_encoder() {
        let width = 64usize;
        let height = 64usize;
        let source = CVPixelBuffer::create(width, height, PIXEL_FORMAT_BGRA)
            .expect("create non-IOSurface source");
        assert!(source.io_surface().is_none());

        let transfer = PixelTransferSession::new().expect("transfer session");
        let backed = encoder_pixel_buffer(source, &transfer).expect("convert to IOSurface");
        let surface = backed.io_surface().expect("IOSurface-backed");
        assert_eq!(surface.width(), width);
        assert_eq!(surface.height(), height);
    }

    #[test]
    fn permission_preflight_returns_a_status_without_prompting() {
        assert!(matches!(
            preflight_permission(),
            ScreenCapturePermission::Granted | ScreenCapturePermission::Denied
        ));
    }
}
