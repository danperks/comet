//! Discrete-event model of one host → one viewer screen share.
//!
//! The host and viewer halves mirror `crates/engine/src/screen/{host,view}.rs`:
//! a latest-wins frame slot feeding a per-viewer send task that only sends
//! frames the viewer can decode ([`DeltaChain`]), frames waiting for space
//! in the 64 KB QUIC datagram buffer (a delta up to 100 ms, then the chain
//! breaks; a keyframe up to 1.2 s, then it is resent once after 15 ms), unacked
//! keyframes retried every 250 ms, keyframe requests and host-side chain
//! breaks answered through the real [`KeyframeGate`] (a forced IDR, or a
//! replay of the cached one on a static screen; deferred breaks re-asked on
//! every held frame and ABR tick), and 1 Hz viewer feedback/ping driving the
//! real [`AbrController`]. Every video byte goes through the real
//! [`Fragmenter::encode_frame_into`] → [`Datagram::decode`] → [`Reassembler`]
//! path, with the viewer pacing its keyframe requests through
//! [`Reassembler::poll_keyframe_request`].
//!
//! Stream mode replaces the datagram path with a TCP-like reliable byte
//! stream carrying the relay's framing: one [`RelayFrame::Video`] WebSocket
//! message per whole frame. A lost segment holds back everything behind it
//! until it is retransmitted. Frames the slot replaced while the socket was
//! busy break the viewer's chain, so the host holds deltas back until the
//! next keyframe.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap, HashMap, VecDeque};
use std::time::Duration;

use zeron_screen_wire::{
    AbrController, AbrSettings, ChainStep, Datagram, DeltaChain, Feedback, Fragmenter,
    KeyframeAction, KeyframeGate, RELAY_VIDEO_HEADER_LEN, Reassembler, ReassemblyStats,
    RelayFrame, RelayVideoFrame, VIDEO_FRAGMENT_HEADER_LEN, WireCodec,
};

use crate::metrics::Recorder;
use crate::net::{CongestionControl, Fate, Link, MS, Mode, Profile, SEC};
use crate::rng::Rng;
use crate::workload::{Encoder, Source, Workload};

/// IPv4 20 + UDP 8 + QUIC short header (1 + 8-byte CID + 2-byte PN) +
/// DATAGRAM frame type/length 3 + AEAD tag 16.
pub const QUIC_PACKET_OVERHEAD: usize = 58;
/// IPv4 20 + TCP 20 + timestamp option 12.
pub const TCP_SEGMENT_OVERHEAD: usize = 52;
/// TLS 1.3 record header 5 + content type 1 + AEAD tag 16.
pub const TLS_RECORD_OVERHEAD: usize = 22;
pub const TCP_MSS: usize = 1448;
/// `transport.datagram_send_buffer_size` in `engine/src/screen/quic.rs`.
const DATAGRAM_SEND_BUFFER: usize = 64 * 1024;
const TCP_SEND_BUFFER: usize = 256 * 1024;
const KEYFRAME_SEND_DEADLINE: u64 = 1_200 * MS;
const DELTA_SEND_DEADLINE: u64 = 100 * MS;
const KEYFRAME_RESEND_DELAY: u64 = 15 * MS;
const KEYFRAME_RETRY_INTERVAL: u64 = 250 * MS;
const REPORT_INTERVAL: u64 = SEC;
/// `STATIC_SCREEN_AFTER` in `engine/src/screen/host.rs`.
const STATIC_SCREEN_AFTER: u64 = 150 * MS;
/// TLS 1.3 records carry at most 16 KiB of plaintext.
const TLS_RECORD_PLAINTEXT: usize = 16 * 1024;
/// Viewer decode + present, added to every shown frame.
const DECODE_LATENCY: u64 = 4 * MS;

#[derive(Debug, Clone)]
pub struct Config {
    pub profile: Profile,
    pub workload: Workload,
    pub seed: u64,
    pub duration_us: u64,
    pub fps: u32,
    pub initial_bps: u32,
    pub abr: AbrSettings,
    pub datagram_len: usize,
}

#[derive(Debug, Clone)]
struct HostFrame {
    id: u64,
    pts: u64,
    keyframe: bool,
    bytes: usize,
}

#[derive(Debug, Clone, Copy)]
struct FrameMeta {
    capture_us: u64,
    /// Replayed cached keyframes repair the decoder but show old content.
    fresh: bool,
    bytes: usize,
}

#[derive(Debug)]
enum Body {
    Datagram(Vec<u8>),
    Segment(u64, u64),
}

#[derive(Debug)]
enum UpMsg {
    Feedback(Vec<u8>),
    Ping(u64),
    KeyframeAck(u64),
    KeyframeRequest,
}

#[derive(Debug)]
enum Event {
    Capture,
    HostWake,
    DownArrive {
        sent_at: u64,
        wire: usize,
        body: Body,
    },
    DownAck {
        sent_at: u64,
        wire: usize,
        cum: u64,
    },
    DownLost {
        sent_at: u64,
        wire: usize,
        segment: Option<(u64, u64)>,
    },
    UpArrive(UpMsg),
    ViewerReport,
    AbrTick,
    KeyframeRetry {
        generation: u64,
    },
    KeyframeResend,
}

struct Scheduled {
    at: u64,
    seq: u64,
    event: Event,
}

impl PartialEq for Scheduled {
    fn eq(&self, other: &Self) -> bool {
        (self.at, self.seq) == (other.at, other.seq)
    }
}
impl Eq for Scheduled {}
impl PartialOrd for Scheduled {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Scheduled {
    fn cmp(&self, other: &Self) -> Ordering {
        (other.at, other.seq).cmp(&(self.at, self.seq))
    }
}

enum Task {
    Idle,
    Writing {
        frame: HostFrame,
        pending: VecDeque<Vec<u8>>,
        deadline: Option<u64>,
        attempt: u8,
        retry: bool,
    },
    ResendWait {
        frame: HostFrame,
        retry: bool,
    },
}

struct Host {
    source: Source,
    encoder: Encoder,
    abr: AbrController,
    fragmenter: Fragmenter,
    keyframes: KeyframeGate,
    chain: DeltaChain,
    last_capture_at: Option<u64>,
    last_rtt: Option<u32>,
    next_wire_id: u64,
    suppress_deltas: bool,
    latest_keyframe: Option<HostFrame>,
    slot: Option<HostFrame>,
    task: Task,
    unacked_keyframe: Option<(HostFrame, u32)>,
    retry_generation: u64,
    pending_feedback: Option<Feedback>,
    last_report_id: Option<u64>,
}

struct Viewer {
    reassembler: Reassembler,
    reported: ReassemblyStats,
    stalled_intervals: u8,
    report_id: u64,
    pending_pings: HashMap<u64, u64>,
    latest_rtt: Option<u32>,
    last_rtt: Option<u32>,
    keyframes_seen: u32,
    /// Stream mode: whole frames received this interval.
    relay_complete: u64,
    recovery_since: Option<u64>,
}

/// Downlink transport state for both modes.
struct Down {
    link: Link,
    cc: CongestionControl,
    wake_at: Option<u64>,
    // Datagram mode: quinn's datagram send buffer.
    datagrams: VecDeque<Vec<u8>>,
    datagram_bytes: usize,
    // Stream mode: sender.
    written: u64,
    snd_nxt: u64,
    snd_una: u64,
    retransmit: VecDeque<(u64, u64)>,
    messages: VecDeque<(u64, Vec<u8>)>,
    /// `(end offset, datagram len, is video)` not yet segmented.
    unsent: VecDeque<(u64, usize, bool)>,
    // Stream mode: receiver.
    rcv_next: u64,
    out_of_order: BTreeMap<u64, u64>,
}

pub struct Sim {
    cfg: Config,
    now: u64,
    seq: u64,
    queue: BinaryHeap<Scheduled>,
    host: Host,
    viewer: Viewer,
    down: Down,
    up: Link,
    frames: HashMap<u64, FrameMeta>,
    pub rec: Recorder,
}

impl Sim {
    pub fn new(cfg: Config) -> Self {
        let rtt_us = cfg.profile.rtt_ms * MS as f64;
        let mss = match cfg.profile.mode {
            Mode::Datagram => cfg.datagram_len + QUIC_PACKET_OVERHEAD,
            Mode::Stream => TCP_MSS + TCP_SEGMENT_OVERHEAD,
        };
        let abr = AbrController::new(cfg.initial_bps, cfg.abr);
        let rec = Recorder {
            abr: vec![(0, abr.current_bps())],
            ..Recorder::default()
        };
        let seed = cfg.seed;
        let mut sim = Self {
            host: Host {
                source: Source::new(cfg.workload, Rng::stream(seed, "source")),
                encoder: Encoder::new(
                    cfg.fps,
                    cfg.workload.idr_demand_bytes(),
                    Rng::stream(seed, "encoder"),
                ),
                abr,
                fragmenter: Fragmenter::new(cfg.datagram_len),
                keyframes: KeyframeGate::new(),
                chain: DeltaChain::new(),
                last_capture_at: None,
                last_rtt: None,
                next_wire_id: 0,
                suppress_deltas: false,
                latest_keyframe: None,
                slot: None,
                task: Task::Idle,
                unacked_keyframe: None,
                retry_generation: 0,
                pending_feedback: None,
                last_report_id: None,
            },
            viewer: Viewer {
                reassembler: Reassembler::new(),
                reported: ReassemblyStats::default(),
                stalled_intervals: 0,
                report_id: 1,
                pending_pings: HashMap::new(),
                latest_rtt: None,
                last_rtt: None,
                keyframes_seen: 0,
                relay_complete: 0,
                recovery_since: None,
            },
            down: Down {
                link: Link::downlink(&cfg.profile, cfg.duration_us, Rng::stream(seed, "down")),
                cc: CongestionControl::new(rtt_us, mss),
                wake_at: None,
                datagrams: VecDeque::new(),
                datagram_bytes: 0,
                written: 0,
                snd_nxt: 0,
                snd_una: 0,
                retransmit: VecDeque::new(),
                messages: VecDeque::new(),
                unsent: VecDeque::new(),
                rcv_next: 0,
                out_of_order: BTreeMap::new(),
            },
            up: Link::uplink(&cfg.profile, Rng::stream(seed, "up")),
            frames: HashMap::new(),
            rec,
            now: 0,
            seq: 0,
            queue: BinaryHeap::new(),
            cfg,
        };
        sim.schedule(0, Event::Capture);
        sim.schedule(REPORT_INTERVAL, Event::ViewerReport);
        sim.schedule(REPORT_INTERVAL, Event::AbrTick);
        sim
    }

    pub fn run(mut self) -> Recorder {
        while let Some(Scheduled { at, event, .. }) = self.queue.pop() {
            if at > self.cfg.duration_us {
                break;
            }
            self.now = at;
            self.handle(event);
        }
        self.rec
    }

    fn schedule(&mut self, at: u64, event: Event) {
        self.seq += 1;
        self.queue.push(Scheduled {
            at,
            seq: self.seq,
            event,
        });
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Capture => self.capture(),
            Event::HostWake => {
                if self.down.wake_at.is_some_and(|at| at <= self.now) {
                    self.down.wake_at = None;
                }
                self.host_progress();
            }
            Event::DownArrive {
                sent_at,
                wire,
                body,
            } => self.down_arrive(sent_at, wire, body),
            Event::DownAck { sent_at, wire, cum } => {
                self.down.cc.on_ack(self.now, sent_at, wire);
                self.down.snd_una = self.down.snd_una.max(cum);
                self.host_progress();
            }
            Event::DownLost {
                sent_at,
                wire,
                segment,
            } => {
                self.down.cc.on_loss(self.now, sent_at, wire);
                if let Some((start, end)) = segment
                    && end > self.down.snd_una
                {
                    self.down.retransmit.push_back((start, end));
                }
                self.host_progress();
            }
            Event::UpArrive(message) => self.host_receive(message),
            Event::ViewerReport => {
                self.viewer_report();
                self.schedule(self.now + REPORT_INTERVAL, Event::ViewerReport);
            }
            Event::AbrTick => {
                self.abr_tick();
                self.schedule(self.now + REPORT_INTERVAL, Event::AbrTick);
            }
            Event::KeyframeRetry { generation } => self.keyframe_retry(generation),
            Event::KeyframeResend => {
                if let Task::ResendWait { frame, retry } =
                    std::mem::replace(&mut self.host.task, Task::Idle)
                {
                    self.start_transmit(frame, 1, retry);
                }
            }
        }
    }

    // ---- host -------------------------------------------------------------

    fn capture(&mut self) {
        let tick = SEC / u64::from(self.cfg.fps);
        let next = self.now + tick;
        self.schedule(next, Event::Capture);
        let Some(content) = self.host.source.tick(self.now) else {
            return;
        };
        self.rec.captured.push(self.now);
        self.host.last_capture_at = Some(self.now);
        let encoded = self
            .host
            .encoder
            .encode(content, self.host.abr.current_bps());
        let id = self.next_id();
        self.frames.insert(
            id,
            FrameMeta {
                capture_us: self.now,
                fresh: true,
                bytes: encoded.bytes,
            },
        );
        if self.host.suppress_deltas && !encoded.keyframe {
            self.rec.suppressed_deltas += 1;
            return;
        }
        let frame = HostFrame {
            id,
            pts: self.now,
            keyframe: encoded.keyframe,
            bytes: encoded.bytes,
        };
        if frame.keyframe {
            self.host.suppress_deltas = false;
            self.host.keyframes.on_keyframe(Duration::from_micros(self.now));
            self.host.latest_keyframe = Some(frame.clone());
        }
        self.publish(frame);
    }

    fn next_id(&mut self) -> u64 {
        let id = self.host.next_wire_id;
        self.host.next_wire_id += 1;
        id
    }

    /// The `frame_slot` watch channel: latest wins.
    fn publish(&mut self, frame: HostFrame) {
        if self.host.slot.replace(frame).is_some() {
            self.rec.slot_overwritten += 1;
        }
        if matches!(self.host.task, Task::Idle) {
            self.next_from_slot();
        }
    }

    /// The send task's `frames.changed()` arm: only frames the viewer can
    /// decode go out.
    fn next_from_slot(&mut self) {
        let Some(frame) = self.host.slot.take() else {
            return;
        };
        match self.host.chain.admit(frame.id, frame.keyframe) {
            ChainStep::Send => self.start_transmit(frame, 0, false),
            ChainStep::Skip { broke } => {
                self.rec.chain_skipped += 1;
                if let Some(skipped) = broke {
                    self.host.abr.record_skipped_frames(skipped);
                    self.rec.send_dropped_frames += skipped;
                    self.keyframe_request(true);
                } else {
                    self.retry_broken_chain();
                }
            }
        }
    }

    fn start_transmit(&mut self, frame: HostFrame, attempt: u8, retry: bool) {
        let data = vec![0xA5; frame.bytes];
        self.rec.frames_transmitted += 1;
        if frame.keyframe {
            self.rec.keyframes_sent += 1;
        }
        let pending: VecDeque<Vec<u8>> = match self.cfg.profile.mode {
            Mode::Datagram => {
                let mut buffer = Vec::new();
                let layout = match self.host.fragmenter.encode_frame_into(
                    frame.id,
                    frame.pts,
                    frame.keyframe,
                    &data,
                    &mut buffer,
                ) {
                    Ok(layout) => layout,
                    Err(err) => panic!("frame {} not fragmentable: {err}", frame.id),
                };
                layout.ranges().map(|range| buffer[range].to_vec()).collect()
            }
            Mode::Stream => VecDeque::from([RelayFrame::Video(RelayVideoFrame {
                frame_id: frame.id,
                pts_micros: frame.pts,
                keyframe: frame.keyframe,
                codec: WireCodec::H264,
                width: 1920,
                height: 1080,
                data,
            })
            .encode()]),
        };
        self.rec.fragments_built += pending.len() as u64;
        let patience = if frame.keyframe {
            KEYFRAME_SEND_DEADLINE
        } else {
            DELTA_SEND_DEADLINE
        };
        let deadline = (self.cfg.profile.mode == Mode::Datagram).then_some(self.now + patience);
        if let Some(deadline) = deadline {
            self.schedule(deadline, Event::HostWake);
        }
        self.host.task = Task::Writing {
            frame,
            pending,
            deadline,
            attempt,
            retry,
        };
        self.host_progress();
    }

    fn send_space(&self) -> usize {
        match self.cfg.profile.mode {
            Mode::Datagram => DATAGRAM_SEND_BUFFER.saturating_sub(self.down.datagram_bytes),
            Mode::Stream => {
                TCP_SEND_BUFFER.saturating_sub((self.down.written - self.down.snd_una) as usize)
            }
        }
    }

    fn write_down(&mut self, datagram: Vec<u8>) {
        match self.cfg.profile.mode {
            Mode::Datagram => {
                self.down.datagram_bytes += datagram.len();
                self.down.datagrams.push_back(datagram);
            }
            Mode::Stream => {
                let ws_header = match datagram.len() {
                    0..126 => 2,
                    126..65_536 => 4,
                    _ => 10,
                };
                let tls = datagram.len().div_ceil(TLS_RECORD_PLAINTEXT) * TLS_RECORD_OVERHEAD;
                self.down.written += (datagram.len() + ws_header + tls) as u64;
                self.down.unsent.push_back((
                    self.down.written,
                    datagram.len(),
                    is_video(self.cfg.profile.mode, &datagram),
                ));
                self.down.messages.push_back((self.down.written, datagram));
            }
        }
    }

    /// Overhead is measured on what actually left the host, not on what
    /// sat in a send buffer when the run ended.
    fn account_sent(&mut self, len: usize, video: bool) {
        if video {
            let header = match self.cfg.profile.mode {
                Mode::Datagram => VIDEO_FRAGMENT_HEADER_LEN,
                Mode::Stream => RELAY_VIDEO_HEADER_LEN,
            };
            self.rec.fragments_sent += 1;
            self.rec.fragment_header_bytes += header as u64;
            self.rec.frame_payload_bytes += (len - header) as u64;
        }
    }

    /// Drive the send task and the transport until neither can move.
    fn host_progress(&mut self) {
        loop {
            self.pump();
            if !self.advance_task() {
                break;
            }
        }
    }

    /// Returns whether the task made progress.
    fn advance_task(&mut self) -> bool {
        let mut wrote = false;
        loop {
            let Task::Writing {
                pending, deadline, ..
            } = &self.host.task
            else {
                return wrote;
            };
            let (front, deadline, remaining) =
                (pending.front().map(Vec::len), *deadline, pending.len());
            let Some(len) = front else {
                self.finish_transmit(0);
                return true;
            };
            if self.send_space() >= len {
                let Task::Writing { pending, .. } = &mut self.host.task else {
                    unreachable!("still writing");
                };
                let datagram = pending.pop_front().expect("front exists");
                self.write_down(datagram);
                wrote = true;
                continue;
            }
            let give_up = deadline.is_some_and(|deadline| self.now >= deadline);
            if give_up {
                self.finish_transmit(remaining);
                return true;
            }
            return wrote;
        }
    }

    fn finish_transmit(&mut self, dropped: usize) {
        let Task::Writing {
            frame,
            attempt,
            retry,
            ..
        } = std::mem::replace(&mut self.host.task, Task::Idle)
        else {
            unreachable!("finish without a write");
        };
        if frame.keyframe && dropped > 0 && attempt == 0 {
            self.host.task = Task::ResendWait { frame, retry };
            self.schedule(self.now + KEYFRAME_RESEND_DELAY, Event::KeyframeResend);
            return;
        }
        if frame.keyframe && dropped > 0 {
            self.keyframe_request(true);
        }
        if dropped > 0 && !frame.keyframe {
            self.rec.send_dropped_frames += 1;
            // The viewer cannot use anything until a keyframe; ask now
            // rather than a round trip later.
            self.host.chain.mark_broken();
            self.keyframe_request(true);
        }
        self.host.abr.record_frame_send(frame.keyframe, dropped);
        if frame.keyframe && !retry && self.cfg.profile.mode == Mode::Datagram {
            self.host.unacked_keyframe = Some((frame, 0));
            self.host.retry_generation += 1;
            let generation = self.host.retry_generation;
            self.schedule(
                self.now + KEYFRAME_RETRY_INTERVAL,
                Event::KeyframeRetry { generation },
            );
        }
        if matches!(self.host.task, Task::Idle) {
            self.next_from_slot();
        }
    }

    fn keyframe_retry(&mut self, generation: u64) {
        if generation != self.host.retry_generation {
            return;
        }
        let Some((frame, attempts)) = self.host.unacked_keyframe.as_mut() else {
            return;
        };
        let should_send = *attempts < 20 || attempts.is_multiple_of(4);
        *attempts += 1;
        let frame = frame.clone();
        self.schedule(
            self.now + KEYFRAME_RETRY_INTERVAL,
            Event::KeyframeRetry { generation },
        );
        if should_send && matches!(self.host.task, Task::Idle) {
            self.rec.retransmits += 1;
            self.start_transmit(frame, 0, true);
        }
    }

    /// `ViewerSignal::KeyframeRequest` with a single viewer.
    /// `local`: the host broke the chain itself rather than the viewer asking.
    fn keyframe_request(&mut self, local: bool) {
        self.rec.keyframe_requests += 1;
        if self.answer_keyframe_request(local) == KeyframeAction::Ignore {
            self.rec.keyframe_requests_coalesced += 1;
        }
    }

    /// A break the gate deferred is asked about again while it lasts.
    fn retry_broken_chain(&mut self) {
        if self.host.chain.is_broken() && !self.host.suppress_deltas {
            self.answer_keyframe_request(true);
        }
    }

    fn answer_keyframe_request(&mut self, local: bool) -> KeyframeAction {
        let screen_static = self
            .host
            .last_capture_at
            .is_none_or(|at| self.now.saturating_sub(at) >= STATIC_SCREEN_AFTER);
        let can_replay = screen_static && self.host.latest_keyframe.is_some();
        let now = Duration::from_micros(self.now);
        let action = if local {
            self.host.keyframes.on_chain_break(now, can_replay)
        } else {
            let rtt = self.host.last_rtt.map(|us| Duration::from_micros(u64::from(us)));
            self.host.keyframes.on_request(now, rtt, can_replay)
        };
        match action {
            KeyframeAction::Ignore => {}
            KeyframeAction::Force => {
                self.host.suppress_deltas = true;
                self.host.encoder.force_keyframe();
            }
            KeyframeAction::Replay => {
                self.host.suppress_deltas = true;
                self.host.encoder.force_keyframe();
                let mut keyframe = self.host.latest_keyframe.clone().expect("cached");
                let original = self.frames.get(&keyframe.id).copied();
                keyframe.id = self.next_id();
                if let Some(meta) = original {
                    self.frames.insert(
                        keyframe.id,
                        FrameMeta {
                            fresh: false,
                            ..meta
                        },
                    );
                }
                self.host.latest_keyframe = Some(keyframe.clone());
                self.publish(keyframe);
            }
        }
        action
    }

    fn host_receive(&mut self, message: UpMsg) {
        match message {
            UpMsg::Feedback(bytes) => {
                if let Ok(Datagram::Feedback(feedback)) = Datagram::decode(&bytes) {
                    let fresh = feedback.report_id == 0
                        || self
                            .host
                            .last_report_id
                            .is_none_or(|previous| feedback.report_id > previous);
                    if fresh {
                        if feedback.report_id != 0 {
                            self.host.last_report_id = Some(feedback.report_id);
                        }
                        self.host.last_rtt = feedback.rtt_micros.or(self.host.last_rtt);
                        self.host.pending_feedback = Some(feedback);
                    }
                }
            }
            UpMsg::Ping(nonce) => {
                let pong = match self.cfg.profile.mode {
                    Mode::Datagram => Datagram::Pong(nonce).encode(),
                    Mode::Stream => RelayFrame::Datagram(Datagram::Pong(nonce)).encode(),
                };
                if self.cfg.profile.mode == Mode::Stream || self.send_space() >= pong.len() {
                    self.write_down(pong);
                    self.host_progress();
                }
            }
            UpMsg::KeyframeAck(frame_id) => {
                if self
                    .host
                    .unacked_keyframe
                    .as_ref()
                    .is_some_and(|(frame, _)| frame.id == frame_id)
                {
                    self.host.unacked_keyframe = None;
                }
            }
            UpMsg::KeyframeRequest => self.keyframe_request(false),
        }
    }

    fn abr_tick(&mut self) {
        self.retry_broken_chain();
        let now = Duration::from_micros(self.now);
        let report = self.host.pending_feedback.take();
        let update = report
            .as_ref()
            .and_then(|report| self.host.abr.on_feedback(report, now))
            .or_else(|| self.host.abr.on_tick(now));
        if let Some(update) = update {
            self.rec.abr.push((self.now, update.bps));
        }
    }

    // ---- transport ----------------------------------------------------------

    fn next_packet(&mut self) -> Option<(usize, Body)> {
        match self.cfg.profile.mode {
            Mode::Datagram => {
                let datagram = self.down.datagrams.front()?;
                Some((
                    datagram.len() + QUIC_PACKET_OVERHEAD,
                    Body::Datagram(Vec::new()),
                ))
            }
            Mode::Stream => {
                while let Some(&(start, end)) = self.down.retransmit.front() {
                    if end <= self.down.snd_una {
                        self.down.retransmit.pop_front();
                        continue;
                    }
                    let start = start.max(self.down.snd_una);
                    return Some((
                        (end - start) as usize + TCP_SEGMENT_OVERHEAD,
                        Body::Segment(start, end),
                    ));
                }
                if self.down.snd_nxt >= self.down.written {
                    return None;
                }
                let end = self.down.written.min(self.down.snd_nxt + TCP_MSS as u64);
                Some((
                    (end - self.down.snd_nxt) as usize + TCP_SEGMENT_OVERHEAD,
                    Body::Segment(self.down.snd_nxt, end),
                ))
            }
        }
    }

    /// Release queued packets as the congestion window and pacer allow.
    fn pump(&mut self) {
        while let Some((wire, body)) = self.next_packet() {
            if !self.down.cc.window_allows(wire) {
                return;
            }
            let ready_at = self.down.cc.next_send_at.ceil() as u64;
            if ready_at > self.now {
                if self.down.wake_at.is_none_or(|at| at > ready_at) {
                    self.down.wake_at = Some(ready_at);
                    self.schedule(ready_at, Event::HostWake);
                }
                return;
            }
            let body = match body {
                Body::Datagram(_) => {
                    let datagram = self.down.datagrams.pop_front().expect("peeked");
                    self.down.datagram_bytes -= datagram.len();
                    self.account_sent(datagram.len(), is_video(self.cfg.profile.mode, &datagram));
                    Body::Datagram(datagram)
                }
                Body::Segment(start, end) => {
                    if self.down.retransmit.front().is_some_and(|(_, e)| *e == end) {
                        self.down.retransmit.pop_front();
                        self.rec.retransmits += 1;
                    } else {
                        self.down.snd_nxt = end;
                        while let Some(&(message_end, len, video)) = self.down.unsent.front()
                            && message_end <= end
                        {
                            self.down.unsent.pop_front();
                            self.account_sent(len, video);
                        }
                    }
                    Body::Segment(start, end)
                }
            };
            let sent_at = self.now;
            self.down.cc.on_send(sent_at, wire);
            self.rec.wire_bytes += wire as u64;
            match self.down.link.send(sent_at, wire) {
                Fate::Arrive(at) => self.schedule(
                    at,
                    Event::DownArrive {
                        sent_at,
                        wire,
                        body,
                    },
                ),
                Fate::QueueDrop | Fate::Lost => {
                    let segment = match body {
                        Body::Segment(start, end) => Some((start, end)),
                        Body::Datagram(_) => None,
                    };
                    let detect = sent_at + self.down.cc.loss_detection_delay();
                    self.schedule(
                        detect,
                        Event::DownLost {
                            sent_at,
                            wire,
                            segment,
                        },
                    );
                }
            }
        }
    }

    fn down_arrive(&mut self, sent_at: u64, wire: usize, body: Body) {
        let cum = match body {
            Body::Datagram(datagram) => {
                self.viewer_datagram(&datagram);
                0
            }
            Body::Segment(start, end) => {
                if end > self.down.rcv_next {
                    self.down.out_of_order.insert(
                        start,
                        end.max(self.down.out_of_order.get(&start).copied().unwrap_or(0)),
                    );
                }
                while let Some((&start, &end)) = self.down.out_of_order.first_key_value() {
                    if start > self.down.rcv_next {
                        break;
                    }
                    self.down.out_of_order.pop_first();
                    self.down.rcv_next = self.down.rcv_next.max(end);
                }
                while self
                    .down
                    .messages
                    .front()
                    .is_some_and(|(end, _)| *end <= self.down.rcv_next)
                {
                    let (_, datagram) = self.down.messages.pop_front().expect("front exists");
                    self.viewer_datagram(&datagram);
                }
                self.down.rcv_next
            }
        };
        let ack_at = match self.up.send(self.now, 64) {
            Fate::Arrive(at) => at,
            // Acks are cumulative; a lost one is covered by the next.
            Fate::QueueDrop | Fate::Lost => self.now + self.up.base_owd_us() as u64 + 2 * MS,
        };
        self.schedule(ack_at, Event::DownAck { sent_at, wire, cum });
    }

    /// Viewer → host. Control messages (and everything in stream mode) are
    /// reliable: a loss costs a retransmission round trip.
    fn send_up(&mut self, message: UpMsg, wire: usize, reliable: bool) {
        let reliable = reliable || self.cfg.profile.mode == Mode::Stream;
        let mut at = self.now;
        for _ in 0..8 {
            match self.up.send(at, wire + QUIC_PACKET_OVERHEAD) {
                Fate::Arrive(arrival) => {
                    self.schedule(arrival, Event::UpArrive(message));
                    return;
                }
                Fate::QueueDrop | Fate::Lost if reliable => {
                    at += (self.cfg.profile.rtt_ms * 1.125) as u64 * MS + MS;
                }
                Fate::QueueDrop | Fate::Lost => return,
            }
        }
    }

    // ---- viewer -------------------------------------------------------------

    fn viewer_datagram(&mut self, bytes: &[u8]) {
        if self.cfg.profile.mode == Mode::Stream {
            // `relay::run_view`: whole frames, decoded as they come.
            match RelayFrame::decode(bytes) {
                Ok(RelayFrame::Video(video)) => {
                    self.viewer.relay_complete += 1;
                    self.show(video.frame_id, video.keyframe, video.data.len());
                }
                Ok(RelayFrame::Datagram(Datagram::Pong(nonce))) => self.viewer_pong(nonce),
                Ok(_) | Err(_) => {}
            }
            return;
        }
        match Datagram::decode(bytes) {
            Ok(Datagram::Video(fragment)) => {
                let mut ready = self.viewer.reassembler.accept(fragment).ok().flatten();
                self.viewer_poll_keyframe_request();
                if let Some(frame_id) = self.viewer.reassembler.take_keyframe_ack() {
                    self.send_up(UpMsg::KeyframeAck(frame_id), 9, false);
                }
                while let Some(frame) = ready {
                    self.show(frame.frame_id, frame.keyframe, frame.data.len());
                    ready = self.viewer.reassembler.next_ready();
                }
            }
            Ok(Datagram::Pong(nonce)) => self.viewer_pong(nonce),
            Ok(_) | Err(_) => {}
        }
    }

    fn viewer_poll_keyframe_request(&mut self) {
        let rtt = self
            .viewer
            .last_rtt
            .map(|us| Duration::from_micros(u64::from(us)));
        if self
            .viewer
            .reassembler
            .poll_keyframe_request(Duration::from_micros(self.now), rtt)
        {
            self.viewer.recovery_since.get_or_insert(self.now);
            self.send_up(UpMsg::KeyframeRequest, 8, true);
        }
    }

    fn viewer_pong(&mut self, nonce: u64) {
        if let Some(sent_at) = self.viewer.pending_pings.remove(&nonce) {
            let rtt = u32::try_from(self.now - sent_at).unwrap_or(u32::MAX).max(1);
            self.viewer.latest_rtt = Some(rtt);
            self.viewer.last_rtt = Some(rtt);
        }
    }

    fn show(&mut self, frame_id: u64, keyframe: bool, bytes: usize) {
        self.viewer.keyframes_seen += u32::from(keyframe);
        if keyframe && let Some(since) = self.viewer.recovery_since.take() {
            self.rec.keyframe_recoveries.push(self.now - since);
        }
        self.rec.delivered_bytes += bytes as u64;
        let meta = self.frames[&frame_id];
        assert_eq!(meta.bytes, bytes, "frame {frame_id} corrupted");
        if meta.fresh {
            self.rec
                .displayed
                .push((meta.capture_us, self.now + DECODE_LATENCY));
        }
    }

    fn viewer_report(&mut self) {
        let stream = self.cfg.profile.mode == Mode::Stream;
        let viewer = &mut self.viewer;
        let observed = viewer.reassembler.stats();
        if viewer.reassembler.inflight_frames() > 0
            && observed.frames_complete == viewer.reported.frames_complete
        {
            viewer.stalled_intervals = viewer.stalled_intervals.saturating_add(1);
        } else {
            viewer.stalled_intervals = 0;
        }
        if viewer.stalled_intervals >= 2 && viewer.reassembler.abandon_inflight() {
            viewer.stalled_intervals = 0;
        }
        let stats = viewer.reassembler.stats();
        let report = if stream {
            Feedback {
                interval_millis: 1000,
                frames_complete: std::mem::take(&mut viewer.relay_complete) as u32,
                keyframes_seen: viewer.keyframes_seen,
                report_id: viewer.report_id,
                decode_latency_micros: DECODE_LATENCY as u32,
                rtt_micros: viewer.latest_rtt.take(),
                ..Feedback::default()
            }
        } else {
            Feedback {
                interval_millis: 1000,
                frames_complete: (stats.frames_complete - viewer.reported.frames_complete) as u32,
                frames_dropped: (stats.frames_dropped - viewer.reported.frames_dropped) as u32,
                stale_fragments: (stats.stale_fragments - viewer.reported.stale_fragments) as u32,
                keyframes_seen: viewer.keyframes_seen,
                report_id: viewer.report_id,
                inflight_frames: viewer.reassembler.inflight_frames(),
                decode_latency_micros: DECODE_LATENCY as u32,
                rtt_micros: viewer.latest_rtt.take(),
                ..Feedback::default()
            }
        };
        viewer.reported = stats;
        viewer.keyframes_seen = 0;
        let report_id = viewer.report_id;
        viewer.report_id += 1;
        viewer
            .pending_pings
            .retain(|_, sent| self.now - *sent < 10 * SEC);
        viewer.pending_pings.insert(report_id, self.now);
        if !stream {
            self.viewer_poll_keyframe_request();
        }
        self.send_up(UpMsg::Ping(report_id), 9, false);
        let bytes = Datagram::Feedback(report).encode();
        let wire = bytes.len();
        self.send_up(UpMsg::Feedback(bytes), wire, false);
    }
}

fn is_video(mode: Mode, message: &[u8]) -> bool {
    let tag = match mode {
        Mode::Datagram => zeron_screen_wire::TAG_VIDEO_FRAGMENT,
        // `RelayFrame::Video`.
        Mode::Stream => 0x03,
    };
    message.first() == Some(&tag)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::profiles;

    fn config(profile: &str, workload: Workload, seconds: u64) -> Config {
        Config {
            profile: profiles().into_iter().find(|p| p.name == profile).unwrap(),
            workload,
            seed: 11,
            duration_us: seconds * SEC,
            fps: 60,
            initial_bps: 12_000_000,
            abr: AbrSettings::for_nominal(12_000_000),
            datagram_len: zeron_screen_wire::MAX_PATH_DATAGRAM_LEN,
        }
    }

    #[test]
    fn lan_delivers_nearly_every_frame_quickly() {
        let rec = Sim::new(config("lan", Workload::Scrolling, 5)).run();
        let s = crate::metrics::summarize(&rec, 5 * SEC, &[(0, 100_000_000)]);
        assert!(s.delivered_fps > 57.0, "{s:?}");
        assert!(s.latency_p95_ms < 30.0, "{s:?}");
        assert_eq!(s.stalls_over_100ms, 0, "{s:?}");
        assert!(s.ttff_ms.unwrap() < 100.0, "{s:?}");
    }

    #[test]
    fn runs_are_reproducible() {
        let a = Sim::new(config("4g-rough", Workload::Video, 4)).run();
        let b = Sim::new(config("4g-rough", Workload::Video, 4)).run();
        assert_eq!(a.displayed, b.displayed);
        assert_eq!(a.abr, b.abr);
        assert_eq!(a.wire_bytes, b.wire_bytes);
    }

    #[test]
    fn rough_links_cost_frames_and_trigger_recovery() {
        let rec = Sim::new(config("cellular-constrained", Workload::Scrolling, 8)).run();
        let s = crate::metrics::summarize(&rec, 8 * SEC, &[(0, 1_200_000)]);
        assert!(s.dropped_pct > 10.0, "{s:?}");
        assert!(rec.keyframe_requests > 0);
        assert!(rec.abr.len() > 1, "ABR reacted: {:?}", rec.abr);
        // Used to never show a frame: a 12 Mbps first IDR on a 1.2 Mbps
        // link, then an IDR per keyframe request.
        assert!(s.ttff_ms.unwrap() < 1_500.0, "{s:?}");
        assert!(rec.abr.last().unwrap().1 < 1_200_000, "{:?}", rec.abr);
    }

    #[test]
    fn losing_one_delta_costs_one_keyframe_not_a_storm() {
        let rec = Sim::new(config("5g-good", Workload::Scrolling, 10)).run();
        let s = crate::metrics::summarize(&rec, 10 * SEC, &[(0, 25_000_000)]);
        assert!(s.delivered_fps > 35.0, "{s:?}");
        assert!(s.latency_p50_ms < 60.0, "{s:?}");
        assert!(rec.keyframes_sent < 30, "{} keyframes", rec.keyframes_sent);
    }

    #[test]
    fn relay_stream_never_loses_fragments_but_blocks() {
        let rec = Sim::new(config("cellular-relay", Workload::Scrolling, 8)).run();
        assert!(rec.retransmits > 0);
        // Reliable delivery: frames go missing only by host coalescing, and
        // every frame that does arrive is intact (checked in the viewer).
        assert!(rec.slot_overwritten > 0 && rec.send_dropped_frames > 0);
        let s = crate::metrics::summarize(&rec, 8 * SEC, &[(0, 1_500_000)]);
        assert!(s.delivered_fps > 0.0, "{s:?}");
        // Head-of-line blocking pushes the tail far past the 110 ms RTT.
        assert!(s.latency_p95_ms > 300.0, "{s:?}");
    }
}
