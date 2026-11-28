//! Discrete-event model of one host → one viewer screen share.
//!
//! The host and viewer halves mirror `crates/engine/src/screen/{host,view}.rs`:
//! a latest-wins frame slot feeding a per-viewer send task, deltas dropped
//! when the QUIC datagram buffer is short of space, keyframes waiting up to
//! 1.2 s for space then resent once after 15 ms, unacked keyframes retried
//! every 250 ms, keyframe requests answered with a replay of the cached IDR
//! plus a forced encoder IDR, and 1 Hz viewer feedback/ping driving the real
//! [`AbrController`]. Every video byte goes through the real
//! [`Fragmenter`] → [`VideoFragment::encode`] → [`Datagram::decode`] →
//! [`Reassembler`] path.
//!
//! Stream mode replaces the datagram path with a TCP-like reliable byte
//! stream (each datagram becomes a WebSocket binary message in its own TLS
//! record), so a lost segment holds back everything behind it until it is
//! retransmitted. The host coalesces: a queued frame that never made it into
//! the socket is replaced by the newest one, and dropping a delta forces an
//! IDR.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap, HashMap, VecDeque};
use std::time::Duration;

use zeron_screen_wire::{
    AbrController, AbrSettings, Datagram, Feedback, Fragmenter, Reassembler, ReassemblyStats,
    VideoFragment,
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
const DATAGRAM_SEND_BUFFER: usize = 512 * 1024;
const TCP_SEND_BUFFER: usize = 256 * 1024;
const KEYFRAME_SEND_DEADLINE: u64 = 1_200 * MS;
const KEYFRAME_RESEND_DELAY: u64 = 15 * MS;
const KEYFRAME_RETRY_INTERVAL: u64 = 250 * MS;
const REPORT_INTERVAL: u64 = SEC;
/// Tag + frame_id + pts + flags + index + count; `video.rs` keeps its
/// constant private.
pub const VIDEO_FRAGMENT_HEADER_LEN: usize = 1 + 8 + 8 + 1 + 2 + 2;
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
    keyframes_seen: u32,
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
                keyframes_seen: 0,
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
        if let Some(stale) = self.host.slot.replace(frame) {
            self.rec.slot_overwritten += 1;
            if self.cfg.profile.mode == Mode::Stream && !stale.keyframe {
                // Coalescing a delta breaks the reference chain.
                self.host.abr.record_frame_send(false, 1);
                self.rec.send_dropped_frames += 1;
                self.host.encoder.force_keyframe();
            }
        }
        if matches!(self.host.task, Task::Idle) {
            self.next_from_slot();
        }
    }

    fn next_from_slot(&mut self) {
        if let Some(frame) = self.host.slot.take() {
            self.start_transmit(frame, 0, false);
        }
    }

    fn start_transmit(&mut self, frame: HostFrame, attempt: u8, retry: bool) {
        let data = vec![0xA5; frame.bytes];
        let fragments =
            match self
                .host
                .fragmenter
                .fragment(frame.id, frame.pts, frame.keyframe, &data)
            {
                Ok(fragments) => fragments,
                Err(err) => panic!("frame {} not fragmentable: {err}", frame.id),
            };
        self.rec.frames_transmitted += 1;
        if frame.keyframe {
            self.rec.keyframes_sent += 1;
        }
        self.rec.fragments_built += fragments.len() as u64;
        let pending = fragments.iter().map(VideoFragment::encode).collect();
        let deadline = (self.cfg.profile.mode == Mode::Datagram && frame.keyframe)
            .then_some(self.now + KEYFRAME_SEND_DEADLINE);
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
                let ws_header = if datagram.len() < 126 { 2 } else { 4 };
                self.down.written += (datagram.len() + ws_header + TLS_RECORD_OVERHEAD) as u64;
                self.down.unsent.push_back((
                    self.down.written,
                    datagram.len(),
                    is_video(&datagram),
                ));
                self.down.messages.push_back((self.down.written, datagram));
            }
        }
    }

    /// Overhead is measured on what actually left the host, not on what
    /// sat in a send buffer when the run ended.
    fn account_sent(&mut self, len: usize, video: bool) {
        if video {
            self.rec.fragments_sent += 1;
            self.rec.fragment_header_bytes += VIDEO_FRAGMENT_HEADER_LEN as u64;
            self.rec.frame_payload_bytes += (len - VIDEO_FRAGMENT_HEADER_LEN) as u64;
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
                frame,
                pending,
                deadline,
                ..
            } = &self.host.task
            else {
                return wrote;
            };
            let (front, keyframe, deadline, remaining) = (
                pending.front().map(Vec::len),
                frame.keyframe,
                *deadline,
                pending.len(),
            );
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
            let give_up = self.cfg.profile.mode == Mode::Datagram
                && (!keyframe || deadline.is_some_and(|deadline| self.now >= deadline));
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
            self.keyframe_request();
        }
        if dropped > 0 && !frame.keyframe {
            self.rec.send_dropped_frames += 1;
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
    fn keyframe_request(&mut self) {
        self.rec.keyframe_requests += 1;
        self.host.suppress_deltas = true;
        if let Some(mut keyframe) = self.host.latest_keyframe.clone() {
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
        self.host.encoder.force_keyframe();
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
                        self.host.pending_feedback = Some(feedback);
                    }
                }
            }
            UpMsg::Ping(nonce) => {
                let pong = Datagram::Pong(nonce).encode();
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
            UpMsg::KeyframeRequest => self.keyframe_request(),
        }
    }

    fn abr_tick(&mut self) {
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
                    self.account_sent(datagram.len(), is_video(&datagram));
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
        match Datagram::decode(bytes) {
            Ok(Datagram::Video(fragment)) => {
                let assembled = self.viewer.reassembler.accept(fragment).ok().flatten();
                if self.viewer.reassembler.take_keyframe_request() {
                    self.viewer.recovery_since.get_or_insert(self.now);
                    self.send_up(UpMsg::KeyframeRequest, 8, true);
                }
                if let Some(frame_id) = self.viewer.reassembler.take_keyframe_ack() {
                    self.send_up(UpMsg::KeyframeAck(frame_id), 9, false);
                }
                let Some(frame) = assembled else {
                    return;
                };
                self.viewer.keyframes_seen += u32::from(frame.keyframe);
                if frame.keyframe
                    && let Some(since) = self.viewer.recovery_since.take()
                {
                    self.rec.keyframe_recoveries.push(self.now - since);
                }
                self.rec.delivered_bytes += frame.data.len() as u64;
                let meta = self.frames[&frame.frame_id];
                assert_eq!(
                    meta.bytes,
                    frame.data.len(),
                    "frame {} corrupted",
                    frame.frame_id
                );
                if meta.fresh {
                    self.rec
                        .displayed
                        .push((meta.capture_us, self.now + DECODE_LATENCY));
                }
            }
            Ok(Datagram::Pong(nonce)) => {
                if let Some(sent_at) = self.viewer.pending_pings.remove(&nonce) {
                    self.viewer.latest_rtt =
                        Some(u32::try_from(self.now - sent_at).unwrap_or(u32::MAX).max(1));
                }
            }
            Ok(_) | Err(_) => {}
        }
    }

    fn viewer_report(&mut self) {
        let viewer = &mut self.viewer;
        let observed = viewer.reassembler.stats();
        if viewer.reassembler.inflight_frames() > 0
            && observed.frames_complete == viewer.reported.frames_complete
        {
            viewer.stalled_intervals = viewer.stalled_intervals.saturating_add(1);
        } else {
            viewer.stalled_intervals = 0;
        }
        let mut request = false;
        if viewer.stalled_intervals >= 2 && viewer.reassembler.abandon_inflight() {
            viewer.stalled_intervals = 0;
            let _ = viewer.reassembler.take_keyframe_request();
            viewer.recovery_since.get_or_insert(self.now);
            request = true;
        }
        let stats = viewer.reassembler.stats();
        let report = Feedback {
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
        };
        viewer.reported = stats;
        viewer.keyframes_seen = 0;
        let report_id = viewer.report_id;
        viewer.report_id += 1;
        viewer
            .pending_pings
            .retain(|_, sent| self.now - *sent < 10 * SEC);
        viewer.pending_pings.insert(report_id, self.now);
        if request {
            self.send_up(UpMsg::KeyframeRequest, 8, true);
        }
        self.send_up(UpMsg::Ping(report_id), 9, false);
        let bytes = Datagram::Feedback(report).encode();
        let wire = bytes.len();
        self.send_up(UpMsg::Feedback(bytes), wire, false);
    }
}

fn is_video(datagram: &[u8]) -> bool {
    datagram.first() == Some(&zeron_screen_wire::TAG_VIDEO_FRAGMENT)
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
            abr: AbrSettings {
                min_bps: 3_000_000,
                max_bps: 24_000_000,
            },
            datagram_len: zeron_screen_wire::MAX_DATAGRAM_LEN,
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
