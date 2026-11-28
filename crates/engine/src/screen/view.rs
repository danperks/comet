//! Viewer-side dial: QUIC to the offered candidates first (the host's own
//! STUN mapping included), then the edge relay the SDP names, then the
//! private-network plaintext TCP fallback.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::net::TcpStream;
use tokio::sync::{Mutex, mpsc, watch};
use zeron_capture::{EncodedVideoFrame, PixelFrame, VideoConfig};
use zeron_proto::screen::{QuicOffer, ScreenEndpoint, SocketCandidate, parse_screen_sdp};
use zeron_screen_wire::{
    ControlMessage, Datagram, Feedback, InputEvent, InputPump, Reassembler, ReassemblyStats,
};

use super::host::FanEvent;
use super::media::{self, MediaMessage};
use super::quic;
use super::relay::{self, RelaySlot};

#[derive(Debug, Clone)]
pub struct ScreenFrame {
    pub config: Option<VideoConfig>,
    pub frame: EncodedVideoFrame,
}

#[derive(Debug, Clone)]
pub struct ViewSession {
    pub session_id: String,
    pub frames: watch::Receiver<Option<ScreenFrame>>,
    /// Raw capture buffers, populated only when host and viewer share a
    /// process. Remote views never update this slot; consumers fall back to
    /// decoding [`Self::frames`].
    pub pixels: watch::Receiver<Option<PixelFrame>>,
    pub status: watch::Receiver<ViewStatus>,
    /// Remote-control events toward the host. Live only on QUIC and relay
    /// views — elsewhere (TCP fallback, same-process views) the receiving end is
    /// dropped and [`InputSender::is_live`] reports it, so the UI can skip
    /// wiring pointer/key handlers entirely.
    pub input: InputSender,
    /// Decode/display pressure recorded by the UI and folded into the next
    /// receiver feedback interval.
    pub pressure: ViewerPressure,
}

#[derive(Debug, Default)]
struct ViewerPressureInner {
    decode_dropped: AtomicU64,
    render_dropped: AtomicU64,
    queue_dropped: AtomicU64,
    max_decode_latency_micros: AtomicU32,
    keyframe_requested: std::sync::atomic::AtomicBool,
    link: std::sync::Mutex<Option<LinkStats>>,
}

/// What a QUIC view measured over its last one-second feedback interval.
/// TCP and same-process views never report one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LinkStats {
    /// Latest ping round trip; kept from an earlier interval when this one's
    /// pong has not come back yet.
    pub rtt_micros: Option<u32>,
    pub frames_complete: u32,
    pub frames_dropped: u32,
}

/// Cross-thread, interval-drained pressure counters for one desktop viewer.
#[derive(Debug, Clone, Default)]
pub struct ViewerPressure {
    inner: Arc<ViewerPressureInner>,
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct PressureSnapshot {
    pub(super) decode_dropped: u32,
    pub(super) render_dropped: u32,
    pub(super) queue_dropped: u32,
    pub(super) decode_latency_micros: u32,
    pub(super) keyframe_requested: bool,
}

impl ViewerPressure {
    pub fn record_decode_drop(&self) {
        self.inner.decode_dropped.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_render_drop(&self) {
        self.inner.render_dropped.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_queue_drop(&self) {
        self.inner.queue_dropped.fetch_add(1, Ordering::Relaxed);
    }

    pub fn observe_decode_latency(&self, latency: Duration) {
        let micros = u32::try_from(latency.as_micros()).unwrap_or(u32::MAX);
        self.inner
            .max_decode_latency_micros
            .fetch_max(micros, Ordering::Relaxed);
    }

    pub fn request_keyframe(&self) {
        self.inner.keyframe_requested.store(true, Ordering::Release);
    }

    /// The link's last interval, once a QUIC view has measured one.
    #[must_use]
    pub fn link(&self) -> Option<LinkStats> {
        *self
            .inner
            .link
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn publish_link(&self, stats: LinkStats) {
        *self
            .inner
            .link
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(stats);
    }

    pub(super) fn drain(&self) -> PressureSnapshot {
        PressureSnapshot {
            decode_dropped: take_u64_as_u32(&self.inner.decode_dropped),
            render_dropped: take_u64_as_u32(&self.inner.render_dropped),
            queue_dropped: take_u64_as_u32(&self.inner.queue_dropped),
            decode_latency_micros: self
                .inner
                .max_decode_latency_micros
                .swap(0, Ordering::Relaxed),
            keyframe_requested: self.inner.keyframe_requested.swap(false, Ordering::AcqRel),
        }
    }
}

fn take_u64_as_u32(counter: &AtomicU64) -> u32 {
    u32::try_from(counter.swap(0, Ordering::Relaxed)).unwrap_or(u32::MAX)
}

/// Queue of viewer input toward the host. Events are coalesced and flushed
/// as one batch per 60 Hz tick by the view task; see
/// [`zeron_screen_wire::InputPump`].
#[derive(Debug, Clone)]
pub struct InputSender {
    tx: mpsc::UnboundedSender<InputEvent>,
}

impl InputSender {
    fn channel() -> (Self, mpsc::UnboundedReceiver<InputEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Self { tx }, rx)
    }

    /// A sender whose events go nowhere, for views that cannot carry input.
    fn dead() -> Self {
        Self::channel().0
    }

    pub fn send(&self, event: InputEvent) {
        let _ = self.tx.send(event);
    }

    /// Whether a transport that can deliver input is (still) attached.
    #[must_use]
    pub fn is_live(&self) -> bool {
        !self.tx.is_closed()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewStatus {
    Connecting,
    Live,
    Failed(String),
    Stopped,
}

#[derive(Clone, Default)]
pub struct ScreenViews {
    inner: Arc<Mutex<std::collections::HashMap<String, OpenView>>>,
    /// This engine's edge, for offers that name a relay room.
    relay: RelaySlot,
}

struct OpenView {
    frames: watch::Receiver<Option<ScreenFrame>>,
    pixels: watch::Receiver<Option<PixelFrame>>,
    /// Keeps a remote view's (never-updated) pixels slot alive so its
    /// receivers stay open for the life of the view. Local views get their
    /// slot from the capture pipeline instead, and this stays `None`.
    _pixels_tx: Option<watch::Sender<Option<PixelFrame>>>,
    status_tx: watch::Sender<ViewStatus>,
    status_rx: watch::Receiver<ViewStatus>,
    input: InputSender,
    pressure: ViewerPressure,
    stop: tokio::sync::mpsc::Sender<()>,
}

impl ScreenViews {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Views that can fall back to the edge relay once `relay` is set.
    pub(crate) fn with_relay(relay: RelaySlot) -> Self {
        Self {
            inner: Arc::default(),
            relay,
        }
    }

    pub(crate) async fn adopt_fan(
        &self,
        session_id: String,
        mut fans: tokio::sync::broadcast::Receiver<FanEvent>,
        initial_config: Option<VideoConfig>,
        mut encoded: watch::Receiver<Option<zeron_capture::EncodedVideoFrame>>,
        pixels: watch::Receiver<Option<PixelFrame>>,
    ) -> ViewSession {
        let (frame_tx, frame_rx) = watch::channel(None);
        let (status_tx, status_rx) = watch::channel(ViewStatus::Live);
        let (stop_tx, mut stop_rx) = tokio::sync::mpsc::channel(1);
        // Same-process views mirror this machine's own screen; input toward
        // yourself is meaningless, so the sender is dead on arrival.
        let input = InputSender::dead();
        let pressure = ViewerPressure::default();
        {
            let mut gate = self.inner.lock().await;
            gate.insert(
                session_id.clone(),
                OpenView {
                    frames: frame_rx.clone(),
                    pixels: pixels.clone(),
                    _pixels_tx: None,
                    status_tx: status_tx.clone(),
                    status_rx: status_rx.clone(),
                    input: input.clone(),
                    pressure: pressure.clone(),
                    stop: stop_tx,
                },
            );
        }
        tokio::spawn(async move {
            let mut config = initial_config;
            loop {
                tokio::select! {
                    _ = stop_rx.recv() => {
                        let _ = status_tx.send(ViewStatus::Stopped);
                        return;
                    }
                    event = fans.recv() => {
                        match event {
                            Ok(FanEvent::Config(next)) => config = Some(next),
                            Ok(FanEvent::CursorPosition { .. }) => {}
                            Ok(FanEvent::Stopped) | Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                let _ = status_tx.send(ViewStatus::Stopped);
                                return;
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        }
                    }
                    changed = encoded.changed() => {
                        if changed.is_err() {
                            let _ = status_tx.send(ViewStatus::Stopped);
                            return;
                        }
                        let frame = encoded.borrow_and_update().clone();
                        if let Some(frame) = frame {
                            let _ = frame_tx.send(Some(ScreenFrame {
                                config: config.clone(),
                                frame,
                            }));
                        }
                    }
                }
            }
        });
        ViewSession {
            session_id,
            frames: frame_rx,
            pixels,
            status: status_rx,
            input,
            pressure,
        }
    }

    pub async fn connect(&self, sdp: &str) -> Result<ViewSession, String> {
        let endpoint = parse_screen_sdp(sdp).ok_or_else(|| "invalid screen offer".to_string())?;
        let (frame_tx, frame_rx) = watch::channel(None);
        let (pixels_tx, pixels_rx) = watch::channel(None);
        let (status_tx, status_rx) = watch::channel(ViewStatus::Connecting);
        let (stop_tx, stop_rx) = tokio::sync::mpsc::channel(1);
        let (input, input_rx) = InputSender::channel();
        let pressure = ViewerPressure::default();
        let session_id = endpoint.session_id.clone();
        {
            let mut gate = self.inner.lock().await;
            gate.insert(
                session_id.clone(),
                OpenView {
                    frames: frame_rx.clone(),
                    pixels: pixels_rx.clone(),
                    _pixels_tx: Some(pixels_tx),
                    status_tx: status_tx.clone(),
                    status_rx: status_rx.clone(),
                    input: input.clone(),
                    pressure: pressure.clone(),
                    stop: stop_tx,
                },
            );
        }
        let relay = endpoint.relay_url.clone().zip(relay::current(&self.relay));
        tokio::spawn(run_view(
            endpoint,
            relay,
            frame_tx,
            status_tx,
            input_rx,
            pressure.clone(),
            stop_rx,
        ));
        Ok(ViewSession {
            session_id,
            frames: frame_rx,
            pixels: pixels_rx,
            status: status_rx,
            input,
            pressure,
        })
    }

    pub async fn existing(&self, session_id: &str) -> Result<ViewSession, String> {
        let gate = self.inner.lock().await;
        let open = gate
            .get(session_id)
            .ok_or_else(|| "unknown screen view".to_string())?;
        Ok(ViewSession {
            session_id: session_id.to_string(),
            frames: open.frames.clone(),
            pixels: open.pixels.clone(),
            status: open.status_rx.clone(),
            input: open.input.clone(),
            pressure: open.pressure.clone(),
        })
    }

    pub async fn stop(&self, session_id: &str) {
        let mut gate = self.inner.lock().await;
        if let Some(open) = gate.remove(session_id) {
            let _ = open.status_tx.send(ViewStatus::Stopped);
            let _ = open.stop.try_send(());
        }
    }

    pub async fn stop_all(&self) {
        let mut gate = self.inner.lock().await;
        for (_, open) in gate.drain() {
            let _ = open.status_tx.send(ViewStatus::Stopped);
            let _ = open.stop.try_send(());
        }
    }
}

/// How long direct QUIC gets before an offer with a relay room goes there.
const RELAY_FALLBACK_AFTER: Duration = Duration::from_secs(2);

async fn run_view(
    endpoint: ScreenEndpoint,
    relay: Option<(String, relay::RelayConfig)>,
    frames: watch::Sender<Option<ScreenFrame>>,
    status: watch::Sender<ViewStatus>,
    input_rx: mpsc::UnboundedReceiver<InputEvent>,
    pressure: ViewerPressure,
    mut stop: tokio::sync::mpsc::Receiver<()>,
) {
    if let Some(offer) = endpoint.quic.clone() {
        let budget = if relay.is_some() {
            RELAY_FALLBACK_AFTER
        } else {
            DIAL_TIMEOUT
        };
        let dialed = tokio::select! {
            result = tokio::time::timeout(budget, dial_quic(&endpoint, &offer)) => {
                result.unwrap_or_else(|_| Err("quic connect timed out".into()))
            }
            _ = stop.recv() => {
                let _ = status.send(ViewStatus::Stopped);
                return;
            }
        };
        match dialed {
            Ok((quic_endpoint, connection)) => {
                run_quic_view(
                    quic_endpoint,
                    connection,
                    &endpoint.token,
                    frames,
                    status,
                    input_rx,
                    pressure,
                    stop,
                )
                .await;
                return;
            }
            Err(err) => {
                tracing::debug!(error = %err, "screen quic dial failed, falling back");
            }
        }
    }
    let mut input_rx = Some(input_rx);
    if let Some((relay_url, config)) = relay {
        let dialed = tokio::select! {
            result = relay::dial_viewer(&relay_url, &config) => result,
            _ = stop.recv() => {
                let _ = status.send(ViewStatus::Stopped);
                return;
            }
        };
        match dialed {
            Ok(socket) => {
                tracing::info!(session = %endpoint.session_id, "screen view on the edge relay");
                let input_rx = input_rx.take().expect("input not yet handed out");
                let outcome = relay::run_view(
                    socket,
                    &endpoint.token,
                    frames,
                    &status,
                    input_rx,
                    pressure,
                    &mut stop,
                )
                .await;
                let _ = status.send(outcome);
                return;
            }
            Err(err) => {
                tracing::debug!(error = %err, "screen relay dial failed, falling back to tcp");
            }
        }
    }
    // TCP keeps remote input disabled, but its reverse half accepts reliable
    // keyframe requests so a coalesced reference frame can recover promptly.
    drop(input_rx);
    let stream = tokio::select! {
        result = dial(&endpoint) => result,
        _ = stop.recv() => {
            let _ = status.send(ViewStatus::Stopped);
            return;
        }
    };
    let mut stream = match stream {
        Ok(stream) => stream,
        Err(err) => {
            let _ = status.send(ViewStatus::Failed(err));
            return;
        }
    };
    if let Err(err) = media::write_handshake(&mut stream, &endpoint.token).await {
        let _ = status.send(ViewStatus::Failed(format!("handshake: {err}")));
        return;
    }
    let (mut read, mut write) = stream.into_split();
    let _ = status.send(ViewStatus::Live);
    let mut config = None;
    let mut recovery_tick = tokio::time::interval(Duration::from_millis(50));
    recovery_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = stop.recv() => {
                let _ = status.send(ViewStatus::Stopped);
                return;
            }
            _ = recovery_tick.tick() => {
                if pressure.drain().keyframe_requested {
                    let _ = quic::write_control(
                        &mut write,
                        &ControlMessage::KeyframeRequest,
                    ).await;
                }
            }
            message = media::read_message(&mut read) => {
                match message {
                    Ok(MediaMessage::Config(next)) => {
                        config = Some(next);
                        let _ = quic::write_control(
                            &mut write,
                            &ControlMessage::KeyframeRequest,
                        ).await;
                    }
                    Ok(MediaMessage::Frame(frame)) => {
                        let _ = frames.send(Some(ScreenFrame {
                            config: config.clone(),
                            frame,
                        }));
                    }
                    Ok(MediaMessage::Goodbye) | Err(_) => {
                        let _ = status.send(ViewStatus::Stopped);
                        return;
                    }
                    Ok(MediaMessage::Error(err)) => {
                        let _ = status.send(ViewStatus::Failed(err));
                        return;
                    }
                }
            }
        }
    }
}

/// Head start given to more-preferred candidates before the next one dials
/// too (happy-eyeballs style): loopback usually answers within this budget,
/// while an unroutable candidate no longer costs its full timeout.
/// All candidates start together. Preference is only tie-break order in
/// `ordered_candidates`; a dead Tailscale or public address must not add
/// hundreds of milliseconds before the LAN dial begins.
const DIAL_STAGGER: Duration = Duration::from_millis(0);
const DIAL_TIMEOUT: Duration = Duration::from_secs(3);

fn ordered_candidates(endpoint: &ScreenEndpoint) -> Vec<SocketCandidate> {
    let mut ordered = endpoint.candidates.clone();
    ordered.sort_by_key(|c| match (c.ip.as_str(), c.kind) {
        ("127.0.0.1" | "::1", _) => 0u8,
        (_, zeron_proto::screen::CandidateKind::Host) => 1,
        (_, zeron_proto::screen::CandidateKind::Srflx) => 2,
    });
    ordered
}

/// Candidates the plaintext fallback may dial: private-network addresses only
/// (see [`media::tcp_fallback_allowed`]).
fn tcp_candidates(endpoint: &ScreenEndpoint) -> Vec<std::net::SocketAddr> {
    ordered_candidates(endpoint)
        .into_iter()
        .filter_map(|c| {
            let ip: std::net::IpAddr = c.ip.parse().ok()?;
            media::tcp_fallback_allowed(ip).then_some(std::net::SocketAddr::new(ip, c.port))
        })
        .collect()
}

/// Dial every candidate concurrently with a preference stagger; the first
/// success wins and dropping the set aborts the rest.
async fn dial(endpoint: &ScreenEndpoint) -> Result<TcpStream, String> {
    let candidates = tcp_candidates(endpoint);
    if candidates.is_empty() {
        return Err(
            "no private-network route to this screen (the unencrypted fallback stays on LAN/VPN)"
                .into(),
        );
    }
    let mut attempts = tokio::task::JoinSet::new();
    for (rank, addr) in candidates.into_iter().enumerate() {
        attempts.spawn(async move {
            tokio::time::sleep(DIAL_STAGGER * rank as u32).await;
            tokio::time::timeout(DIAL_TIMEOUT, TcpStream::connect(addr))
                .await
                .map_err(|_| format!("direct connect timed out ({addr})"))?
                .map_err(|err| format!("direct connect failed ({addr}): {err}"))
        });
    }
    let mut last = "direct connect failed".to_string();
    while let Some(joined) = attempts.join_next().await {
        match joined {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(err)) => last = err,
            Err(_) => {}
        }
    }
    Err(last)
}

/// Where the QUIC listener can be reached: every candidate's address at the
/// offered port, except that the host's public address goes to the port its
/// own socket's STUN probe saw (the port a NAT actually mapped), and that
/// mapping is dialed even when no TCP candidate named its address.
fn quic_targets(endpoint: &ScreenEndpoint, offer: &QuicOffer) -> Vec<std::net::SocketAddr> {
    let mut targets = Vec::new();
    for candidate in ordered_candidates(endpoint) {
        let Ok(ip) = candidate.ip.parse::<std::net::IpAddr>() else {
            continue;
        };
        let port = match offer.srflx {
            Some(mapped) if std::net::IpAddr::V4(*mapped.ip()) == ip => mapped.port(),
            _ => offer.port,
        };
        targets.push(std::net::SocketAddr::new(ip, port));
    }
    if let Some(mapped) = offer.srflx {
        targets.push(std::net::SocketAddr::V4(mapped));
    }
    let mut seen = std::collections::HashSet::new();
    targets.retain(|addr| seen.insert(*addr));
    targets
}

/// Same race as [`dial`], against the offered QUIC port with the pinned
/// certificate.
async fn dial_quic(
    endpoint: &ScreenEndpoint,
    offer: &QuicOffer,
) -> Result<(quinn::Endpoint, quinn::Connection), String> {
    let mut attempts = tokio::task::JoinSet::new();
    for (rank, addr) in quic_targets(endpoint, offer).into_iter().enumerate() {
        let cert = offer.cert_sha256_hex.clone();
        attempts.spawn(async move {
            tokio::time::sleep(DIAL_STAGGER * rank as u32).await;
            tokio::time::timeout(DIAL_TIMEOUT, quic::connect(addr, &cert))
                .await
                .map_err(|_| format!("quic connect timed out ({addr})"))?
        });
    }
    let mut last = "quic connect failed".to_string();
    while let Some(joined) = attempts.join_next().await {
        match joined {
            Ok(Ok(pair)) => return Ok(pair),
            Ok(Err(err)) => last = err,
            Err(_) => {}
        }
    }
    Err(last)
}

#[expect(clippy::too_many_arguments)]
async fn run_quic_view(
    quic_endpoint: quinn::Endpoint,
    connection: quinn::Connection,
    token: &str,
    frames: watch::Sender<Option<ScreenFrame>>,
    status: watch::Sender<ViewStatus>,
    mut input_rx: mpsc::UnboundedReceiver<InputEvent>,
    pressure: ViewerPressure,
    mut stop: tokio::sync::mpsc::Receiver<()>,
) {
    let (mut send, mut recv) = match connection.open_bi().await {
        Ok(pair) => pair,
        Err(err) => {
            let _ = status.send(ViewStatus::Failed(format!("quic stream: {err}")));
            return;
        }
    };
    if let Err(err) = media::write_handshake(&mut send, token).await {
        let _ = status.send(ViewStatus::Failed(format!("handshake: {err}")));
        return;
    }
    let _ = status.send(ViewStatus::Live);
    // Force an IDR so the picture starts now, not at the next scheduled
    // keyframe.
    let _ = quic::write_control(&mut send, &ControlMessage::KeyframeRequest).await;

    // `read_control` is not cancellation-safe, so control reads get their own
    // task and reach the select loop through a channel.
    let (control_tx, mut control_rx) = tokio::sync::mpsc::channel(8);
    let control_reader = tokio::spawn(async move {
        while let Ok(message) = quic::read_control(&mut recv).await {
            if control_tx.send(message).await.is_err() {
                break;
            }
        }
    });

    let mut config: Option<VideoConfig> = None;
    let mut reassembler = Reassembler::new();
    let started_at = Instant::now();
    let mut reported = ReassemblyStats::default();
    let mut keyframes_seen: u32 = 0;
    let mut feedback = tokio::time::interval(Duration::from_secs(1));
    feedback.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut report_id = 0_u64;
    let mut pending_pings = std::collections::HashMap::<u64, Instant>::new();
    let mut latest_rtt_micros: Option<u32> = None;
    let mut last_rtt_micros: Option<u32> = None;
    let mut stalled_inflight_intervals = 0_u8;
    // Input runs latched to a 60 Hz pump: raw UI events queue between ticks,
    // each tick sends at most one coalesced batch datagram.
    let mut pump = InputPump::new();
    let mut input_open = true;
    let mut input_tick = tokio::time::interval(Duration::from_millis(16));
    input_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut pending_releases = std::collections::BTreeMap::<u64, (Vec<u8>, u32)>::new();
    let mut release_retry = tokio::time::interval(Duration::from_millis(100));
    release_retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let outcome = loop {
        tokio::select! {
            _ = stop.recv() => break ViewStatus::Stopped,
            event = input_rx.recv(), if input_open => match event {
                Some(event) => pump.push(event),
                // Every UI handle is gone; keep the view alive, stop polling.
                None => input_open = false,
            },
            _ = input_tick.tick() => {
                if let Some(batch) = pump.flush() {
                    let sequence = batch.sequence;
                    let repeats = if batch.events.iter().any(|event| matches!(
                        event,
                        InputEvent::PointerButton { pressed: false, .. }
                            | InputEvent::Key { pressed: false, .. }
                    )) {
                        3
                    } else {
                        1
                    };
                    let encoded = Datagram::Input(batch).encode();
                    if repeats > 1 {
                        pending_releases.insert(sequence, (encoded.clone(), 0));
                    }
                    for _ in 0..repeats {
                        let _ = connection.send_datagram(encoded.clone().into());
                    }
                }
            }
            _ = release_retry.tick(), if !pending_releases.is_empty() => {
                pending_releases.retain(|_, (encoded, attempts)| {
                    if *attempts < 20 || (*attempts).is_multiple_of(10) {
                        let _ = connection.send_datagram(encoded.clone().into());
                    }
                    *attempts = attempts.saturating_add(1);
                    true
                });
            }
            control = control_rx.recv() => match control {
                Some(ControlMessage::Config(wire)) => {
                    config = Some(quic::video_config(&wire));
                    // Frame ids remain session-global across capture-tier
                    // changes. Keep the horizon so delayed old datagrams stay
                    // stale, and request an IDR for the new decoder config.
                    let _ = connection
                        .send_datagram(Datagram::ConfigAck.encode().into());
                    let _ = quic::write_control(
                        &mut send,
                        &ControlMessage::KeyframeRequest,
                    ).await;
                }
                Some(ControlMessage::Error(err)) => break ViewStatus::Failed(err),
                Some(ControlMessage::Goodbye) | None => break ViewStatus::Stopped,
                Some(ControlMessage::KeyframeRequest | ControlMessage::Hello { .. }) => {}
            },
            datagram = connection.read_datagram() => match datagram {
                Ok(bytes) => {
                    match Datagram::decode(&bytes) {
                        Ok(Datagram::Video(fragment)) => {
                            let mut assembled = reassembler.accept(fragment).ok().flatten();
                            let rtt = last_rtt_micros
                                .map(|micros| Duration::from_micros(u64::from(micros)));
                            if reassembler.poll_keyframe_request(started_at.elapsed(), rtt) {
                                let _ = quic::write_control(
                                    &mut send,
                                    &ControlMessage::KeyframeRequest,
                                )
                                .await;
                            }
                            if let Some(frame_id) = reassembler.take_keyframe_ack() {
                                let _ = connection.send_datagram(
                                    Datagram::KeyframeAck(frame_id).encode().into(),
                                );
                            }
                            // Deltas that waited behind a retransmitted IDR come
                            // out together. The watch slot keeps only the latest,
                            // so let its reader take each in turn.
                            let mut first = true;
                            while let Some(frame) = assembled.take() {
                                if !first {
                                    tokio::task::yield_now().await;
                                }
                                first = false;
                                keyframes_seen += u32::from(frame.keyframe);
                                let _ = frames.send(Some(ScreenFrame {
                                    config: config.clone(),
                                    frame: EncodedVideoFrame {
                                        frame_id: frame.frame_id,
                                        pts_micros: frame.pts_micros,
                                        keyframe: frame.keyframe,
                                        data: frame.data.into(),
                                    },
                                }));
                                assembled = reassembler.next_ready();
                            }
                        }
                        Ok(Datagram::Pong(nonce)) => {
                            if let Some(sent_at) = pending_pings.remove(&nonce) {
                                latest_rtt_micros = Some(
                                    u32::try_from(sent_at.elapsed().as_micros())
                                        .unwrap_or(u32::MAX)
                                        .max(1),
                                );
                            }
                        }
                        Ok(Datagram::Ping(nonce)) => {
                            let _ = connection
                                .send_datagram(Datagram::Pong(nonce).encode().into());
                        }
                        Ok(Datagram::InputAck(sequence)) => {
                            pending_releases.retain(|pending, _| *pending > sequence);
                        }
                        // The desktop viewer shows its own native pointer
                        // over the stage, so the host cursor is not drawn.
                        Ok(
                            Datagram::Input(_)
                            | Datagram::Feedback(_)
                            | Datagram::ConfigAck
                            | Datagram::KeyframeAck(_)
                            | Datagram::CursorPosition { .. },
                        )
                        | Err(_) => {}
                    }
                }
                Err(_) => break ViewStatus::Stopped,
            },
            _ = feedback.tick() => {
                let observed = reassembler.stats();
                if reassembler.inflight_frames() > 0
                    && observed.frames_complete == reported.frames_complete
                {
                    stalled_inflight_intervals = stalled_inflight_intervals.saturating_add(1);
                } else {
                    stalled_inflight_intervals = 0;
                }
                if stalled_inflight_intervals >= 2 && reassembler.abandon_inflight() {
                    stalled_inflight_intervals = 0;
                }
                // Also repeats a request whose keyframe never arrived, on a
                // screen too static to send the fragments that would trigger it.
                let rtt = last_rtt_micros.map(|micros| Duration::from_micros(u64::from(micros)));
                if reassembler.poll_keyframe_request(started_at.elapsed(), rtt) {
                    let _ = quic::write_control(
                        &mut send,
                        &ControlMessage::KeyframeRequest,
                    ).await;
                }
                let stats = reassembler.stats();
                last_rtt_micros = latest_rtt_micros.or(last_rtt_micros);
                pressure.publish_link(LinkStats {
                    rtt_micros: last_rtt_micros,
                    frames_complete: (stats.frames_complete - reported.frames_complete) as u32,
                    frames_dropped: (stats.frames_dropped - reported.frames_dropped) as u32,
                });
                let client = pressure.drain();
                if client.keyframe_requested {
                    let _ = quic::write_control(
                        &mut send,
                        &ControlMessage::KeyframeRequest,
                    ).await;
                }
                let report = Feedback {
                    interval_millis: 1000,
                    frames_complete: (stats.frames_complete - reported.frames_complete) as u32,
                    frames_dropped: (stats.frames_dropped - reported.frames_dropped) as u32,
                    stale_fragments: (stats.stale_fragments - reported.stale_fragments) as u32,
                    keyframes_seen,
                    report_id,
                    inflight_frames: reassembler.inflight_frames(),
                    decode_dropped: client.decode_dropped,
                    render_dropped: client.render_dropped,
                    queue_dropped: client.queue_dropped,
                    decode_latency_micros: client.decode_latency_micros,
                    rtt_micros: latest_rtt_micros.take(),
                };
                reported = stats;
                keyframes_seen = 0;
                pending_pings.retain(|_, sent_at| sent_at.elapsed() < Duration::from_secs(10));
                pending_pings.insert(report_id, Instant::now());
                let _ = connection.send_datagram(Datagram::Ping(report_id).encode().into());
                let _ = connection.send_datagram(Datagram::Feedback(report).encode().into());
                report_id = report_id.saturating_add(1);
            }
        }
    };
    control_reader.abort();
    let _ = status.send(outcome);
    connection.close(0u32.into(), b"view closed");
    quic_endpoint.close(0u32.into(), b"view closed");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tcp_fallback_never_dials_public_candidates() {
        use zeron_proto::screen::{CandidateKind, SocketCandidate, encode_screen_sdp};
        let candidate = |ip: &str, kind| SocketCandidate {
            ip: ip.into(),
            port: 4000,
            kind,
        };
        let sdp = encode_screen_sdp(
            "s",
            "t",
            4000,
            None,
            &[
                candidate("203.0.113.4", CandidateKind::Srflx),
                candidate("192.168.1.20", CandidateKind::Host),
                candidate("127.0.0.1", CandidateKind::Host),
                candidate("8.8.8.8", CandidateKind::Host),
            ],
        );
        let endpoint = parse_screen_sdp(&sdp).unwrap();
        let dialed: Vec<String> = tcp_candidates(&endpoint)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(dialed, ["127.0.0.1:4000", "192.168.1.20:4000"]);

        let public_only = encode_screen_sdp(
            "s",
            "t",
            4000,
            None,
            &[candidate("203.0.113.4", CandidateKind::Srflx)],
        );
        let endpoint = parse_screen_sdp(&public_only).unwrap();
        assert!(tcp_candidates(&endpoint).is_empty());
    }

    #[test]
    fn quic_dials_the_hosts_own_mapping_for_its_public_address() {
        use zeron_proto::screen::{CandidateKind, SocketCandidate, encode_screen_sdp};
        let candidate = |ip: &str, kind| SocketCandidate {
            ip: ip.into(),
            port: 4000,
            kind,
        };
        let mut offer = QuicOffer {
            port: 4001,
            cert_sha256_hex: "ab".repeat(32),
            srflx: Some("203.0.113.4:61001".parse().unwrap()),
        };
        let sdp = encode_screen_sdp(
            "s",
            "t",
            4000,
            Some(&offer),
            &[
                candidate("192.168.1.20", CandidateKind::Host),
                candidate("203.0.113.4", CandidateKind::Srflx),
            ],
        );
        let endpoint = parse_screen_sdp(&sdp).unwrap();
        let targets: Vec<String> = quic_targets(&endpoint, endpoint.quic.as_ref().unwrap())
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(targets, ["192.168.1.20:4001", "203.0.113.4:61001"]);

        // A cold TCP STUN cache left no srflx candidate: the mapping alone.
        let sdp = encode_screen_sdp(
            "s",
            "t",
            4000,
            Some(&offer),
            &[candidate("192.168.1.20", CandidateKind::Host)],
        );
        let endpoint = parse_screen_sdp(&sdp).unwrap();
        let targets: Vec<String> = quic_targets(&endpoint, endpoint.quic.as_ref().unwrap())
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(targets, ["192.168.1.20:4001", "203.0.113.4:61001"]);

        // An older host: its public address at the listening port, as before.
        offer.srflx = None;
        let sdp = encode_screen_sdp(
            "s",
            "t",
            4000,
            Some(&offer),
            &[candidate("203.0.113.4", CandidateKind::Srflx)],
        );
        let endpoint = parse_screen_sdp(&sdp).unwrap();
        let targets: Vec<String> = quic_targets(&endpoint, endpoint.quic.as_ref().unwrap())
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(targets, ["203.0.113.4:4001"]);
    }

    #[test]
    fn viewer_pressure_drains_interval_counters_and_max_latency() {
        let pressure = ViewerPressure::default();
        pressure.record_decode_drop();
        pressure.record_render_drop();
        pressure.record_queue_drop();
        pressure.observe_decode_latency(Duration::from_millis(12));
        pressure.observe_decode_latency(Duration::from_millis(8));

        let first = pressure.drain();
        assert_eq!(first.decode_dropped, 1);
        assert_eq!(first.render_dropped, 1);
        assert_eq!(first.queue_dropped, 1);
        assert_eq!(first.decode_latency_micros, 12_000);
        assert_eq!(pressure.drain().decode_dropped, 0);
        assert_eq!(pressure.drain().decode_latency_micros, 0);
    }
}
