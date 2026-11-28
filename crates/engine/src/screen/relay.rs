//! The edge relay: screen media over the edge's authenticated WebSocket
//! (`/screen/{session}/ws`, `ScreenRelayRoom` in `edge/`), for a viewer whose
//! direct QUIC dial cannot reach the host (5G CGNAT, symmetric NAT, a
//! firewall that drops inbound UDP). Frames are [`RelayFrame`]s.
//!
//! The host keeps one idle socket per share and streams only while the room
//! reports a viewer and that viewer has presented the session token
//! ([`ControlMessage::Hello`]): a share whose viewers all made it direct
//! sends the edge nothing but keepalives.

use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use futures::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tokio_util::sync::CancellationToken;
use zeron_capture::{EncodedVideoFrame, VideoConfig};
use zeron_rpc::TokenSource;
use zeron_screen_wire::{
    ChainStep, ControlMessage, Datagram, DeltaChain, Feedback, InputEvent, InputPump, RelayFrame,
    RelayVideoFrame,
};

use super::host::{FanEvent, ViewerSignal};
use super::quic;
use super::view::{LinkStats, ScreenFrame, ViewStatus, ViewerPressure};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// A keyframe rides one message.
const MAX_MESSAGE: usize = 8 * 1024 * 1024;
const DIAL_TIMEOUT: Duration = Duration::from_secs(10);
/// Under the room's idle cutoff; the room answers `ping` with `pong`.
const KEEPALIVE: Duration = Duration::from_secs(20);
const RECONNECT_MAX: Duration = Duration::from_secs(30);
/// A viewer repeats its Hello until the host's config arrives: the host's
/// socket may join the room after the viewer's first Hello went by.
const HELLO_RETRY: Duration = Duration::from_secs(1);

/// Where this engine's edge is and how to authenticate to it.
#[derive(Clone)]
pub struct RelayConfig {
    edge_url: String,
    tokens: Arc<dyn TokenSource>,
}

impl RelayConfig {
    pub fn new(edge_url: impl Into<String>, tokens: Arc<dyn TokenSource>) -> Self {
        Self {
            edge_url: edge_url.into(),
            tokens,
        }
    }

    /// The share's relay room, as the SDP advertises it.
    pub(crate) fn session_url(&self, session_id: &str) -> Option<String> {
        let mut url = url::Url::parse(&self.edge_url).ok()?;
        let scheme = match url.scheme() {
            "https" | "wss" => "wss",
            "http" | "ws" => "ws",
            _ => return None,
        };
        url.set_scheme(scheme).ok()?;
        url.set_path(&format!("/screen/{session_id}/ws"));
        url.set_query(None);
        url.set_fragment(None);
        Some(url.to_string())
    }

    pub(crate) fn tokens(&self) -> Arc<dyn TokenSource> {
        self.tokens.clone()
    }
}

/// Shared by the hub and the views; set once the engine has an edge and auth.
pub(crate) type RelaySlot = Arc<StdMutex<Option<RelayConfig>>>;

pub(crate) fn current(slot: &RelaySlot) -> Option<RelayConfig> {
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Open `url?role=…` with the edge bearer.
async fn dial(url: &str, role: &str, tokens: &dyn TokenSource) -> Result<Socket, String> {
    let bearer = tokens
        .token()
        .await
        .map_err(|e| format!("relay credentials: {e}"))?;
    let mut url = url::Url::parse(url).map_err(|e| format!("relay url: {e}"))?;
    url.query_pairs_mut().clear().append_pair("role", role);
    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|e| format!("relay request: {e}"))?;
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {bearer}")
            .parse()
            .map_err(|_| "relay bearer is not a header value".to_string())?,
    );
    let config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
        max_message_size: Some(MAX_MESSAGE + 64),
        max_frame_size: Some(MAX_MESSAGE + 64),
        ..Default::default()
    };
    let (socket, _) = tokio::time::timeout(
        DIAL_TIMEOUT,
        tokio_tungstenite::connect_async_with_config(request, Some(config), true),
    )
    .await
    .map_err(|_| "relay dial timed out".to_string())?
    .map_err(|e| format!("relay dial: {e}"))?;
    Ok(socket)
}

fn binary(frame: &RelayFrame) -> Message {
    Message::Binary(frame.encode())
}

fn relay_video(frame: &EncodedVideoFrame, config: &VideoConfig) -> RelayFrame {
    let wire = quic::wire_config(config);
    RelayFrame::Video(RelayVideoFrame {
        frame_id: frame.frame_id,
        pts_micros: frame.pts_micros,
        keyframe: frame.keyframe,
        codec: wire.codec,
        width: wire.width,
        height: wire.height,
        data: frame.data.to_vec(),
    })
}

/// A share's end of its relay room.
pub(crate) struct HostRelay {
    pub url: String,
    pub tokens: Arc<dyn TokenSource>,
    /// The session token from the SDP, which a viewer must present.
    pub token: String,
    pub fans: broadcast::Receiver<FanEvent>,
    pub frames: watch::Receiver<Option<EncodedVideoFrame>>,
    pub config: Arc<StdMutex<Option<VideoConfig>>>,
    pub signals: mpsc::Sender<ViewerSignal>,
    pub stop: CancellationToken,
}

enum HostOutcome {
    /// The share is over.
    Ended,
    /// The socket went; dial again.
    Lost,
}

/// Keep the share's relay socket open (redialing with backoff) until the
/// share ends.
pub(crate) async fn run_host(mut relay: HostRelay) {
    let mut backoff = Duration::from_secs(1);
    loop {
        let dialed = tokio::select! {
            _ = relay.stop.cancelled() => return,
            dialed = dial(&relay.url, "host", relay.tokens.as_ref()) => dialed,
        };
        match dialed {
            Ok(socket) => {
                backoff = Duration::from_secs(1);
                tracing::debug!(url = %relay.url, "screen relay host connected");
                if matches!(serve_host(&mut relay, socket).await, HostOutcome::Ended) {
                    return;
                }
            }
            Err(err) => tracing::debug!(error = %err, "screen relay host dial failed"),
        }
        tokio::select! {
            _ = relay.stop.cancelled() => return,
            _ = tokio::time::sleep(backoff) => {}
        }
        backoff = (backoff * 2).min(RECONNECT_MAX);
    }
}

async fn serve_host(relay: &mut HostRelay, socket: Socket) -> HostOutcome {
    let (mut write, mut read) = socket.split();
    let viewer_id = format!("relay-{}", crate::new_id());
    let mut viewers = 0u32;
    let mut streaming = false;
    let mut config = relay.config.lock().ok().and_then(|slot| slot.clone());
    let mut last_input_sequence = 0u64;
    let mut chain = DeltaChain::new();
    let mut keepalive = tokio::time::interval(KEEPALIVE);
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let outcome = loop {
        tokio::select! {
            _ = relay.stop.cancelled() => {
                if streaming {
                    let _ = write.send(binary(&RelayFrame::Control(ControlMessage::Goodbye))).await;
                }
                break HostOutcome::Ended;
            }
            _ = keepalive.tick() => {
                if write.send(Message::Text("ping".into())).await.is_err() {
                    break HostOutcome::Lost;
                }
            }
            message = read.next() => {
                let bytes = match message {
                    Some(Ok(Message::Binary(bytes))) => bytes,
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break HostOutcome::Lost,
                    Some(Ok(_)) => continue,
                };
                let mut replies = Vec::new();
                match RelayFrame::decode(&bytes) {
                    Ok(RelayFrame::Presence { viewers: count }) => {
                        viewers = count;
                        if count == 0 && streaming {
                            streaming = false;
                            let _ = relay.signals.send(ViewerSignal::Disconnected {
                                viewer_id: viewer_id.clone(),
                            }).await;
                        }
                    }
                    Ok(RelayFrame::Control(ControlMessage::Hello { token })) => {
                        if token != relay.token {
                            replies.push(RelayFrame::Control(ControlMessage::Error("unauthorized".into())));
                        } else {
                            // The Hello itself proves a viewer is there,
                            // whichever of it and the count arrived first.
                            viewers = viewers.max(1);
                            if !streaming {
                                streaming = true;
                                last_input_sequence = 0;
                                let _ = relay.signals.send(ViewerSignal::Connected {
                                    viewer_id: viewer_id.clone(),
                                    feedback_capable: true,
                                }).await;
                            }
                            // Every Hello is a decoder starting over: config,
                            // then the next keyframe.
                            config = relay.config.lock().ok().and_then(|slot| slot.clone()).or(config);
                            if let Some(config) = &config {
                                replies.push(RelayFrame::Control(ControlMessage::Config(quic::wire_config(config))));
                            }
                            relay.frames.borrow_and_update();
                            chain = DeltaChain::new();
                            let _ = relay.signals.send(ViewerSignal::KeyframeRequest).await;
                        }
                    }
                    Ok(RelayFrame::Control(ControlMessage::KeyframeRequest)) if streaming => {
                        let _ = relay.signals.send(ViewerSignal::KeyframeRequest).await;
                    }
                    Ok(RelayFrame::Datagram(datagram)) if streaming => match datagram {
                        Datagram::Input(batch) => {
                            replies.push(RelayFrame::Datagram(Datagram::InputAck(batch.sequence)));
                            if batch.sequence > last_input_sequence {
                                let reset_before = last_input_sequence != 0
                                    && batch.sequence > last_input_sequence.saturating_add(1);
                                last_input_sequence = batch.sequence;
                                let _ = relay.signals.send(ViewerSignal::Input { batch, reset_before }).await;
                            }
                        }
                        Datagram::Feedback(feedback) => {
                            let _ = relay.signals.send(ViewerSignal::Feedback {
                                viewer_id: viewer_id.clone(),
                                feedback,
                            }).await;
                        }
                        Datagram::Ping(nonce) => replies.push(RelayFrame::Datagram(Datagram::Pong(nonce))),
                        _ => {}
                    },
                    Ok(_) => {}
                    Err(err) => tracing::debug!(error = %err, "bad screen relay frame"),
                }
                for reply in replies {
                    if write.send(binary(&reply)).await.is_err() {
                        break;
                    }
                }
            }
            event = relay.fans.recv() => match event {
                Ok(FanEvent::Config(next)) => {
                    if streaming
                        && write.send(binary(&RelayFrame::Control(ControlMessage::Config(quic::wire_config(&next))))).await.is_err()
                    {
                        break HostOutcome::Lost;
                    }
                    config = Some(next);
                }
                Ok(FanEvent::CursorPosition { x, y, visible }) => {
                    if streaming
                        && write.send(binary(&RelayFrame::Datagram(Datagram::CursorPosition { x, y, visible }))).await.is_err()
                    {
                        break HostOutcome::Lost;
                    }
                }
                Ok(FanEvent::Stopped) | Err(broadcast::error::RecvError::Closed) => {
                    if streaming {
                        let _ = write.send(binary(&RelayFrame::Control(ControlMessage::Goodbye))).await;
                    }
                    break HostOutcome::Ended;
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
            },
            // The watch slot coalesces: a slow socket skips to the newest
            // frame. Deltas after the gap would not decode, so they are held
            // back and every held one asks the session for a keyframe.
            changed = relay.frames.changed(), if streaming && viewers > 0 => {
                if changed.is_err() {
                    break HostOutcome::Ended;
                }
                let frame = relay.frames.borrow_and_update().clone();
                if let (Some(frame), Some(config)) = (frame, config.as_ref()) {
                    match chain.admit(frame.frame_id, frame.keyframe) {
                        ChainStep::Send => {
                            if write.send(binary(&relay_video(&frame, config))).await.is_err() {
                                break HostOutcome::Lost;
                            }
                            let _ = relay.signals.try_send(ViewerSignal::FrameSent {
                                keyframe: frame.keyframe,
                                dropped_fragments: 0,
                            });
                        }
                        ChainStep::Skip { broke } => {
                            let _ = relay.signals.try_send(ViewerSignal::ChainBroken {
                                skipped: broke.unwrap_or(0),
                            });
                        }
                    }
                }
            }
        }
    };
    if streaming {
        let _ = relay
            .signals
            .send(ViewerSignal::Disconnected { viewer_id })
            .await;
    }
    let _ = write.close().await;
    outcome
}

/// Join `relay_url` as a viewer. Fails only if the socket cannot open.
pub(crate) async fn dial_viewer(relay_url: &str, relay: &RelayConfig) -> Result<Socket, String> {
    dial(relay_url, "viewer", relay.tokens.as_ref()).await
}

/// Drive a relay view to its end: present the token, decode whole frames,
/// send input and 1 Hz feedback. Returns how it ended.
pub(crate) async fn run_view(
    socket: Socket,
    token: &str,
    frames: watch::Sender<Option<ScreenFrame>>,
    status: &watch::Sender<ViewStatus>,
    mut input_rx: mpsc::UnboundedReceiver<InputEvent>,
    pressure: ViewerPressure,
    stop: &mut mpsc::Receiver<()>,
) -> ViewStatus {
    let (mut write, mut read) = socket.split();
    let hello = binary(&RelayFrame::Control(ControlMessage::Hello {
        token: token.to_string(),
    }));
    if write.send(hello.clone()).await.is_err() {
        return ViewStatus::Failed("relay closed before the host answered".into());
    }
    let _ = status.send(ViewStatus::Live);
    let mut config: Option<VideoConfig> = None;
    let mut hello_retry = tokio::time::interval(HELLO_RETRY);
    hello_retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    hello_retry.reset();
    let mut feedback = tokio::time::interval(Duration::from_secs(1));
    feedback.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut keepalive = tokio::time::interval(KEEPALIVE);
    keepalive.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    keepalive.reset();
    let mut pump = InputPump::new();
    let mut input_open = true;
    let mut input_tick = tokio::time::interval(Duration::from_millis(16));
    input_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut report_id = 0u64;
    let mut pending_pings = std::collections::HashMap::<u64, Instant>::new();
    let mut latest_rtt_micros: Option<u32> = None;
    let mut last_rtt_micros: Option<u32> = None;
    let mut frames_complete = 0u32;
    let mut keyframes_seen = 0u32;
    let outcome = loop {
        let outgoing: Option<Message> = tokio::select! {
            _ = stop.recv() => break ViewStatus::Stopped,
            _ = hello_retry.tick(), if config.is_none() => Some(hello.clone()),
            _ = keepalive.tick() => Some(Message::Text("ping".into())),
            event = input_rx.recv(), if input_open => {
                match event {
                    Some(event) => pump.push(event),
                    None => input_open = false,
                }
                None
            }
            // The socket is reliable: one send per batch, no release repeats.
            _ = input_tick.tick() => pump
                .flush()
                .map(|batch| binary(&RelayFrame::Datagram(Datagram::Input(batch)))),
            _ = feedback.tick() => {
                last_rtt_micros = latest_rtt_micros.or(last_rtt_micros);
                pressure.publish_link(LinkStats {
                    rtt_micros: last_rtt_micros,
                    frames_complete,
                    frames_dropped: 0,
                });
                let client = pressure.drain();
                if client.keyframe_requested
                    && write.send(binary(&RelayFrame::Control(ControlMessage::KeyframeRequest))).await.is_err()
                {
                    break ViewStatus::Stopped;
                }
                let report = Feedback {
                    interval_millis: 1000,
                    frames_complete,
                    keyframes_seen,
                    report_id,
                    decode_dropped: client.decode_dropped,
                    render_dropped: client.render_dropped,
                    queue_dropped: client.queue_dropped,
                    decode_latency_micros: client.decode_latency_micros,
                    rtt_micros: latest_rtt_micros.take(),
                    ..Feedback::default()
                };
                frames_complete = 0;
                keyframes_seen = 0;
                pending_pings.retain(|_, sent_at| sent_at.elapsed() < Duration::from_secs(10));
                pending_pings.insert(report_id, Instant::now());
                if write.send(binary(&RelayFrame::Datagram(Datagram::Ping(report_id)))).await.is_err() {
                    break ViewStatus::Stopped;
                }
                report_id = report_id.saturating_add(1);
                Some(binary(&RelayFrame::Datagram(Datagram::Feedback(report))))
            }
            message = read.next() => {
                let bytes = match message {
                    Some(Ok(Message::Binary(bytes))) => bytes,
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break ViewStatus::Stopped,
                    Some(Ok(_)) => continue,
                };
                match RelayFrame::decode(&bytes) {
                    Ok(RelayFrame::Control(ControlMessage::Config(wire))) => {
                        config = Some(quic::video_config(&wire));
                        Some(binary(&RelayFrame::Control(ControlMessage::KeyframeRequest)))
                    }
                    Ok(RelayFrame::Control(ControlMessage::Error(err))) => break ViewStatus::Failed(err),
                    Ok(RelayFrame::Control(ControlMessage::Goodbye)) => break ViewStatus::Stopped,
                    Ok(RelayFrame::Video(video)) => {
                        frames_complete = frames_complete.saturating_add(1);
                        keyframes_seen += u32::from(video.keyframe);
                        let _ = frames.send(Some(ScreenFrame {
                            config: config.clone(),
                            frame: EncodedVideoFrame {
                                frame_id: video.frame_id,
                                pts_micros: video.pts_micros,
                                keyframe: video.keyframe,
                                data: video.data.into(),
                            },
                        }));
                        None
                    }
                    Ok(RelayFrame::Datagram(Datagram::Pong(nonce))) => {
                        if let Some(sent_at) = pending_pings.remove(&nonce) {
                            latest_rtt_micros = Some(
                                u32::try_from(sent_at.elapsed().as_micros())
                                    .unwrap_or(u32::MAX)
                                    .max(1),
                            );
                        }
                        None
                    }
                    Ok(RelayFrame::Datagram(Datagram::Ping(nonce))) => {
                        Some(binary(&RelayFrame::Datagram(Datagram::Pong(nonce))))
                    }
                    // The desktop viewer draws its own pointer.
                    Ok(_) => None,
                    Err(err) => {
                        tracing::debug!(error = %err, "bad screen relay frame");
                        None
                    }
                }
            }
        };
        if let Some(message) = outgoing
            && write.send(message).await.is_err()
        {
            break ViewStatus::Stopped;
        }
    };
    let _ = write.close().await;
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
    use zeron_capture::VideoCodec;
    use zeron_proto::screen::{CandidateKind, SocketCandidate, encode_screen_sdp_relayed};
    use zeron_rpc::StaticToken;

    /// `ScreenRelayRoom` in miniature: one host, any number of viewers,
    /// presence to the host, bytes passed through. Counts the video frames
    /// the host sent.
    #[derive(Default)]
    struct Room {
        host: Option<mpsc::UnboundedSender<Message>>,
        viewers: HashMap<u64, mpsc::UnboundedSender<Message>>,
        next: u64,
        host_video_frames: usize,
    }

    impl Room {
        fn presence(&self) {
            if let Some(host) = &self.host {
                let count = self.viewers.len() as u32;
                let _ = host.send(binary(&RelayFrame::Presence { viewers: count }));
            }
        }
    }

    async fn mock_room(bearer: &'static str) -> (String, Arc<StdMutex<Room>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("ws://{}", listener.local_addr().unwrap());
        let room = Arc::new(StdMutex::new(Room::default()));
        let shared = room.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let room = shared.clone();
                tokio::spawn(async move {
                    let mut role = String::new();
                    let check = |request: &Request, response: Response| {
                        let authorized = request
                            .headers()
                            .get("authorization")
                            .is_some_and(|value| value == format!("Bearer {bearer}").as_str());
                        role = request
                            .uri()
                            .query()
                            .unwrap_or_default()
                            .trim_start_matches("role=")
                            .to_string();
                        if authorized {
                            Ok(response)
                        } else {
                            let mut refused = ErrorResponse::new(Some("unauthenticated".into()));
                            *refused.status_mut() = 401u16.try_into().unwrap();
                            Err(refused)
                        }
                    };
                    let Ok(socket) = tokio_tungstenite::accept_hdr_async(stream, check).await
                    else {
                        return;
                    };
                    let (mut write, mut read) = socket.split();
                    let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
                    tokio::spawn(async move {
                        while let Some(message) = rx.recv().await {
                            if write.send(message).await.is_err() {
                                break;
                            }
                        }
                    });
                    let host = role == "host";
                    let id = {
                        let mut room = room.lock().unwrap();
                        room.next += 1;
                        let id = room.next;
                        if host {
                            room.host = Some(tx);
                        } else {
                            room.viewers.insert(id, tx);
                        }
                        room.presence();
                        id
                    };
                    while let Some(Ok(message)) = read.next().await {
                        let Message::Binary(bytes) = message else {
                            continue;
                        };
                        let mut room = room.lock().unwrap();
                        if host {
                            if bytes.first() == Some(&0x03) {
                                room.host_video_frames += 1;
                            }
                            for viewer in room.viewers.values() {
                                let _ = viewer.send(Message::Binary(bytes.clone()));
                            }
                        } else if let Some(host) = &room.host {
                            let _ = host.send(Message::Binary(bytes));
                        }
                    }
                    let mut room = room.lock().unwrap();
                    if host {
                        room.host = None;
                    } else {
                        room.viewers.remove(&id);
                        room.presence();
                    }
                });
            }
        });
        (base, room)
    }

    fn h264() -> VideoConfig {
        VideoConfig {
            codec: VideoCodec::H264,
            width: 1280,
            height: 720,
            fps: 30,
            parameter_sets: vec![vec![0x67, 1, 2], vec![0x68, 3]],
        }
    }

    fn frame(frame_id: u64, keyframe: bool) -> EncodedVideoFrame {
        EncodedVideoFrame {
            frame_id,
            pts_micros: frame_id * 33_000,
            keyframe,
            data: vec![0, 0, 0, 1, 0x65, frame_id as u8].into(),
        }
    }

    struct Host {
        fans: broadcast::Sender<FanEvent>,
        frames: watch::Sender<Option<EncodedVideoFrame>>,
        signals: mpsc::Receiver<ViewerSignal>,
        stop: CancellationToken,
    }

    fn start_host(url: String, bearer: &str, token: &str) -> Host {
        let (fans, fan_rx) = broadcast::channel(16);
        let (frames, frame_rx) = watch::channel(None);
        let (signal_tx, signals) = mpsc::channel(64);
        let stop = CancellationToken::new();
        tokio::spawn(run_host(HostRelay {
            url,
            tokens: Arc::new(StaticToken(bearer.into())),
            token: token.into(),
            fans: fan_rx,
            frames: frame_rx,
            config: Arc::new(StdMutex::new(Some(h264()))),
            signals: signal_tx,
            stop: stop.clone(),
        }));
        Host {
            fans,
            frames,
            signals,
            stop,
        }
    }

    async fn next_signal(
        signals: &mut mpsc::Receiver<ViewerSignal>,
        wanted: impl Fn(&ViewerSignal) -> bool,
    ) -> ViewerSignal {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let signal = signals.recv().await.expect("host relay alive");
                if wanted(&signal) {
                    return signal;
                }
            }
        })
        .await
        .expect("signal in time")
    }

    fn relayed_sdp(relay_url: &str, token: &str) -> String {
        // No QUIC offer and a public-only candidate: the relay is the only way.
        encode_screen_sdp_relayed(
            "s1",
            token,
            9,
            None,
            &[SocketCandidate {
                ip: "203.0.113.9".into(),
                port: 9,
                kind: CandidateKind::Srflx,
            }],
            Some(relay_url),
        )
    }

    #[test]
    fn the_relay_room_url_follows_the_edge() {
        let tokens: Arc<dyn TokenSource> = Arc::new(StaticToken("t".into()));
        let config = RelayConfig::new("https://zeron.example/base?x=1", tokens.clone());
        assert_eq!(
            config.session_url("abc").as_deref(),
            Some("wss://zeron.example/screen/abc/ws")
        );
        let local = RelayConfig::new("http://127.0.0.1:8787", tokens.clone());
        assert_eq!(
            local.session_url("abc").as_deref(),
            Some("ws://127.0.0.1:8787/screen/abc/ws")
        );
        assert_eq!(
            RelayConfig::new("file:///x", tokens).session_url("abc"),
            None
        );
    }

    /// Host and desktop viewer through the room: nothing streams before the
    /// viewer presents the token; then config, video, input and feedback
    /// all cross, and the host hears when the viewer leaves.
    #[tokio::test]
    async fn host_and_viewer_share_a_screen_through_the_relay() {
        let (base, room) = mock_room("zd1.good").await;
        let url = format!("{base}/screen/s1/ws");
        let mut host = start_host(url.clone(), "zd1.good", "session-token");

        // Wait for the host to join, then publish frames nobody watches.
        tokio::time::timeout(Duration::from_secs(5), async {
            while room.lock().unwrap().host.is_none() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("host joins the room");
        host.frames.send_replace(Some(frame(1, true)));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            room.lock().unwrap().host_video_frames,
            0,
            "idle with no viewer"
        );

        let views =
            super::super::ScreenViews::with_relay(Arc::new(StdMutex::new(Some(RelayConfig::new(
                base.replace("ws://", "http://"),
                Arc::new(StaticToken("zd1.good".into())),
            )))));
        let view = views
            .connect(&relayed_sdp(&url, "session-token"))
            .await
            .expect("view opens");
        let connected = next_signal(&mut host.signals, |s| {
            matches!(s, ViewerSignal::Connected { .. })
        })
        .await;
        let ViewerSignal::Connected {
            feedback_capable, ..
        } = connected
        else {
            unreachable!()
        };
        assert!(feedback_capable);
        next_signal(&mut host.signals, |s| {
            matches!(s, ViewerSignal::KeyframeRequest)
        })
        .await;

        // A whole keyframe (bigger than any datagram) arrives in one piece,
        // with the config the Hello brought.
        let big = EncodedVideoFrame {
            data: vec![7u8; 40_000].into(),
            ..frame(2, true)
        };
        host.frames.send_replace(Some(big.clone()));
        let mut frames = view.frames.clone();
        let got = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                frames.changed().await.unwrap();
                if let Some(got) = frames.borrow_and_update().clone() {
                    return got;
                }
            }
        })
        .await
        .expect("frame relayed");
        assert_eq!(got.frame, big);
        assert_eq!(got.config, Some(h264()));
        assert_eq!(*view.status.borrow(), ViewStatus::Live);
        assert!(view.input.is_live(), "a relay view carries input");

        // Frame 3 never reached the relay task: the viewer could not decode
        // 4, so it waits for the keyframe the host is asked for.
        let relayed = room.lock().unwrap().host_video_frames;
        host.frames.send_replace(Some(frame(4, false)));
        let broke = next_signal(&mut host.signals, |s| {
            matches!(s, ViewerSignal::ChainBroken { .. })
        })
        .await;
        assert!(matches!(broke, ViewerSignal::ChainBroken { skipped: 1 }));
        host.frames.send_replace(Some(frame(5, true)));
        let got = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                frames.changed().await.unwrap();
                if let Some(got) = frames.borrow_and_update().clone() {
                    return got;
                }
            }
        })
        .await
        .expect("keyframe relayed");
        assert_eq!(got.frame, frame(5, true));
        assert_eq!(room.lock().unwrap().host_video_frames, relayed + 1);

        view.input.send(InputEvent::PointerMove { x: 0.5, y: 0.5 });
        let input = next_signal(&mut host.signals, |s| {
            matches!(s, ViewerSignal::Input { .. })
        })
        .await;
        let ViewerSignal::Input { batch, .. } = input else {
            unreachable!()
        };
        assert_eq!(
            batch.events,
            vec![InputEvent::PointerMove { x: 0.5, y: 0.5 }]
        );

        next_signal(&mut host.signals, |s| {
            matches!(s, ViewerSignal::Feedback { .. })
        })
        .await;
        // The viewer's ping came back as the host's pong.
        tokio::time::timeout(Duration::from_secs(5), async {
            while view
                .pressure
                .link()
                .and_then(|link| link.rtt_micros)
                .is_none()
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("relay round trip measured");

        views.stop("s1").await;
        next_signal(&mut host.signals, |s| {
            matches!(s, ViewerSignal::Disconnected { .. })
        })
        .await;
        host.stop.cancel();
        drop(host.fans);
    }

    #[tokio::test]
    async fn a_viewer_without_the_session_token_gets_nothing() {
        let (base, room) = mock_room("zd1.good").await;
        let url = format!("{base}/screen/s1/ws");
        let mut host = start_host(url.clone(), "zd1.good", "session-token");
        host.frames.send_replace(Some(frame(1, true)));
        let views = super::super::ScreenViews::with_relay(Arc::new(StdMutex::new(Some(
            RelayConfig::new(base.clone(), Arc::new(StaticToken("zd1.good".into()))),
        ))));
        let view = views.connect(&relayed_sdp(&url, "guessed")).await.unwrap();
        let mut status = view.status.clone();
        let failed = tokio::time::timeout(
            Duration::from_secs(5),
            status.wait_for(|s| matches!(s, ViewStatus::Failed(_))),
        )
        .await
        .expect("refused in time")
        .unwrap()
        .clone();
        assert_eq!(failed, ViewStatus::Failed("unauthorized".into()));
        assert!(
            host.signals.try_recv().is_err(),
            "the host never counted it"
        );
        assert_eq!(room.lock().unwrap().host_video_frames, 0);
        host.stop.cancel();
    }

    #[tokio::test]
    async fn the_relay_refuses_a_bad_bearer() {
        let (base, _room) = mock_room("zd1.good").await;
        let relay = RelayConfig::new(base.clone(), Arc::new(StaticToken("zd1.bad".into())));
        let err = dial_viewer(&format!("{base}/screen/s1/ws"), &relay)
            .await
            .expect_err("401");
        assert!(err.contains("401"), "{err}");
    }
}
