//! Video fragments (host → viewer) and feedback (viewer → host).

use std::collections::{BTreeMap, VecDeque};
use std::ops::Range;
use std::time::Duration;

use crate::{MAX_DATAGRAM_LEN, MAX_FRAME_LEN, Reader, TAG_FEEDBACK, TAG_VIDEO_FRAGMENT, WireError};

/// One slice of an encoded access unit. Layout after the tag byte:
///
/// ```text
/// u64 frame_id | u64 pts_micros | u8 flags | u16 index | u16 count | payload
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFragment {
    pub frame_id: u64,
    pub pts_micros: u64,
    pub keyframe: bool,
    pub fragment_index: u16,
    pub fragment_count: u16,
    pub payload: Vec<u8>,
}

/// Tag + frame_id + pts + flags + index + count.
pub const VIDEO_FRAGMENT_HEADER_LEN: usize = 1 + 8 + 8 + 1 + 2 + 2;

const FLAG_KEYFRAME: u8 = 1;

fn write_fragment_header(
    out: &mut Vec<u8>,
    frame_id: u64,
    pts_micros: u64,
    keyframe: bool,
    index: u16,
    count: u16,
) {
    out.push(TAG_VIDEO_FRAGMENT);
    out.extend_from_slice(&frame_id.to_be_bytes());
    out.extend_from_slice(&pts_micros.to_be_bytes());
    out.push(if keyframe { FLAG_KEYFRAME } else { 0 });
    out.extend_from_slice(&index.to_be_bytes());
    out.extend_from_slice(&count.to_be_bytes());
}

impl VideoFragment {
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(VIDEO_FRAGMENT_HEADER_LEN + self.payload.len());
        self.encode_into(&mut out);
        out
    }

    /// Appends this fragment's datagram to `out`, so a sender can reuse one
    /// buffer instead of allocating per fragment.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        write_fragment_header(
            out,
            self.frame_id,
            self.pts_micros,
            self.keyframe,
            self.fragment_index,
            self.fragment_count,
        );
        out.extend_from_slice(&self.payload);
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        let mut r = Reader::new(bytes);
        if r.u8()? != TAG_VIDEO_FRAGMENT {
            return Err(WireError::Invalid("not a video fragment"));
        }
        let frame_id = r.u64()?;
        let pts_micros = r.u64()?;
        let flags = r.u8()?;
        let fragment_index = r.u16()?;
        let fragment_count = r.u16()?;
        if fragment_count == 0 || fragment_index >= fragment_count {
            return Err(WireError::Invalid("fragment index out of range"));
        }
        Ok(Self {
            frame_id,
            pts_micros,
            keyframe: flags & FLAG_KEYFRAME != 0,
            fragment_index,
            fragment_count,
            payload: r.rest().to_vec(),
        })
    }
}

/// Splits an encoded access unit into datagram-sized [`VideoFragment`]s.
#[derive(Debug, Clone)]
pub struct Fragmenter {
    max_payload: usize,
}

impl Default for Fragmenter {
    fn default() -> Self {
        Self::new(MAX_DATAGRAM_LEN)
    }
}

/// Where each datagram of one access unit sits in the buffer that
/// [`Fragmenter::encode_frame_into`] filled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameDatagrams {
    start: usize,
    end: usize,
    stride: usize,
    count: usize,
}

impl FrameDatagrams {
    #[must_use]
    pub const fn len(&self) -> usize {
        self.count
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Byte range of datagram `index` (`0..len()`).
    #[must_use]
    pub fn range(&self, index: usize) -> Range<usize> {
        let start = self.start + index * self.stride;
        start..(start + self.stride).min(self.end)
    }

    pub fn ranges(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        (0..self.count).map(|index| self.range(index))
    }
}

impl Fragmenter {
    /// `max_datagram` is the whole-datagram budget, header included.
    #[must_use]
    pub fn new(max_datagram: usize) -> Self {
        Self {
            max_payload: max_datagram
                .saturating_sub(VIDEO_FRAGMENT_HEADER_LEN)
                .max(1),
        }
    }

    /// Whole-datagram size of every fragment but a frame's last.
    #[must_use]
    pub const fn datagram_len(&self) -> usize {
        VIDEO_FRAGMENT_HEADER_LEN + self.max_payload
    }

    fn fragment_count(&self, data: &[u8]) -> Result<u16, WireError> {
        if data.is_empty() {
            return Err(WireError::Invalid("empty frame"));
        }
        if data.len() > MAX_FRAME_LEN {
            return Err(WireError::FrameTooLarge(data.len()));
        }
        u16::try_from(data.len().div_ceil(self.max_payload))
            .map_err(|_| WireError::FrameTooLarge(data.len()))
    }

    pub fn fragment(
        &self,
        frame_id: u64,
        pts_micros: u64,
        keyframe: bool,
        data: &[u8],
    ) -> Result<Vec<VideoFragment>, WireError> {
        let count = self.fragment_count(data)?;
        Ok(data
            .chunks(self.max_payload)
            .enumerate()
            .map(|(index, chunk)| VideoFragment {
                frame_id,
                pts_micros,
                keyframe,
                fragment_index: index as u16,
                fragment_count: count,
                payload: chunk.to_vec(),
            })
            .collect())
    }

    /// Fragments and encodes `data` straight into `out` (appended), byte for
    /// byte what [`Self::fragment`] + [`VideoFragment::encode`] produce, but
    /// with one copy and no per-fragment allocation.
    pub fn encode_frame_into(
        &self,
        frame_id: u64,
        pts_micros: u64,
        keyframe: bool,
        data: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<FrameDatagrams, WireError> {
        let count = self.fragment_count(data)?;
        let start = out.len();
        out.reserve(usize::from(count) * VIDEO_FRAGMENT_HEADER_LEN + data.len());
        for (index, chunk) in data.chunks(self.max_payload).enumerate() {
            write_fragment_header(out, frame_id, pts_micros, keyframe, index as u16, count);
            out.extend_from_slice(chunk);
        }
        Ok(FrameDatagrams {
            start,
            end: out.len(),
            stride: self.datagram_len(),
            count: usize::from(count),
        })
    }
}

/// A frame rebuilt from its fragments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssembledFrame {
    pub frame_id: u64,
    pub pts_micros: u64,
    pub keyframe: bool,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReassemblyStats {
    pub frames_complete: u64,
    /// Frames lost in transit: never seen, or given up on with fragments
    /// still missing.
    pub frames_dropped: u64,
    /// Fragments that belonged to an already-retired (older) frame.
    pub stale_fragments: u64,
    /// Deltas thrown away because the decoder had no reference for them
    /// (waiting for a keyframe after a loss). They are the cost of an earlier
    /// loss, not more of it, so they stay out of `frames_dropped`.
    pub frames_discarded: u64,
}

/// Frames that may wait behind an incomplete keyframe (about a second at
/// 60 fps) before it is given up on.
const MAX_PENDING_FRAMES: usize = 64;

/// Floor for repeating an unanswered keyframe request; see
/// [`Reassembler::poll_keyframe_request`].
pub const KEYFRAME_REQUEST_INTERVAL: Duration = Duration::from_millis(350);

/// In-order reassembly. Frames are handed out in `frame_id` order and only
/// when the decoder can use them: a keyframe, or the delta right after the
/// last frame handed out.
///
/// Over lossy datagrams the next complete picture matters, never the
/// backlog, so an incomplete delta is given up on as soon as a newer frame
/// completes. An incomplete keyframe is different: the host retransmits it
/// until acked, so it is kept (with the deltas that follow it) until it
/// completes or a newer keyframe does.
#[derive(Debug)]
pub struct Reassembler {
    pending: BTreeMap<u64, Partial>,
    ready: VecDeque<AssembledFrame>,
    /// Newest frame_id ever handed out or given up on; older fragments are stale.
    horizon: Option<u64>,
    stats: ReassemblyStats,
    awaiting_keyframe: bool,
    keyframe_request_pending: bool,
    last_keyframe_request_at: Option<Duration>,
    last_completed_keyframe_id: Option<u64>,
    keyframe_ack_pending: Option<u64>,
}

#[derive(Debug)]
struct Partial {
    pts_micros: u64,
    keyframe: bool,
    slots: Vec<Option<Vec<u8>>>,
    filled: usize,
}

impl Partial {
    fn complete(&self) -> bool {
        self.filled == self.slots.len()
    }
}

#[derive(Clone, Copy)]
enum Fate {
    Delivered,
    Lost,
    Discarded,
}

impl Default for Reassembler {
    fn default() -> Self {
        Self {
            pending: BTreeMap::new(),
            ready: VecDeque::new(),
            horizon: None,
            stats: ReassemblyStats::default(),
            awaiting_keyframe: true,
            keyframe_request_pending: false,
            last_keyframe_request_at: None,
            last_completed_keyframe_id: None,
            keyframe_ack_pending: None,
        }
    }
}

impl Reassembler {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn stats(&self) -> ReassemblyStats {
        self.stats
    }

    /// Frames started but not yet handed out.
    #[must_use]
    pub fn inflight_frames(&self) -> u32 {
        u32::try_from(self.pending.len()).unwrap_or(u32::MAX)
    }

    /// Whether the decoder is cut off until the next keyframe.
    #[must_use]
    pub const fn awaiting_keyframe(&self) -> bool {
        self.awaiting_keyframe
    }

    /// Abandon every aged partial frame and advance the horizon so their
    /// late fragments cannot poison the next recovery keyframe.
    pub fn abandon_inflight(&mut self) -> bool {
        if self.pending.is_empty() {
            return false;
        }
        while let Some((frame_id, partial)) = self.pending.pop_first() {
            self.retire(frame_id, partial.keyframe, Fate::Lost);
        }
        self.awaiting_keyframe = true;
        self.keyframe_request_pending = true;
        true
    }

    /// Whether the decoder just lost its reference. Set once per loss, not
    /// for every delta that arrives afterwards; see
    /// [`Self::poll_keyframe_request`] for the paced repeat.
    #[must_use]
    pub fn take_keyframe_request(&mut self) -> bool {
        std::mem::take(&mut self.keyframe_request_pending)
    }

    /// Whether to send a keyframe request now: at once when the decoder loses
    /// its reference, then at most every `max(2 × rtt, 350 ms)` while it is
    /// still waiting and no keyframe is arriving. `now` is any monotonic clock.
    pub fn poll_keyframe_request(&mut self, now: Duration, rtt: Option<Duration>) -> bool {
        let due = if std::mem::take(&mut self.keyframe_request_pending) {
            true
        } else if self.awaiting_keyframe && !self.keyframe_in_flight() {
            let interval = rtt.map_or(KEYFRAME_REQUEST_INTERVAL, |rtt| {
                rtt.saturating_mul(2).max(KEYFRAME_REQUEST_INTERVAL)
            });
            self.last_keyframe_request_at
                .is_none_or(|at| now.saturating_sub(at) >= interval)
        } else {
            false
        };
        if due {
            self.last_keyframe_request_at = Some(now);
        }
        due
    }

    pub fn take_keyframe_ack(&mut self) -> Option<u64> {
        self.keyframe_ack_pending.take()
    }

    /// Frames that became ready together with the one [`Self::accept`]
    /// returned (deltas that were waiting behind a keyframe), oldest first.
    pub fn next_ready(&mut self) -> Option<AssembledFrame> {
        self.ready.pop_front()
    }

    fn keyframe_in_flight(&self) -> bool {
        self.pending.values().any(|partial| partial.keyframe)
    }

    /// Feed one fragment; returns the oldest frame that is ready to decode.
    /// Drain the rest with [`Self::next_ready`].
    pub fn accept(&mut self, fragment: VideoFragment) -> Result<Option<AssembledFrame>, WireError> {
        if usize::from(fragment.fragment_count) * MAX_DATAGRAM_LEN > MAX_FRAME_LEN {
            return Err(WireError::FrameTooLarge(
                usize::from(fragment.fragment_count) * MAX_DATAGRAM_LEN,
            ));
        }
        let frame_id = fragment.frame_id;
        if self.horizon.is_some_and(|newest| frame_id <= newest) {
            if fragment.keyframe && self.last_completed_keyframe_id == Some(frame_id) {
                self.keyframe_ack_pending = Some(frame_id);
            }
            self.stats.stale_fragments += 1;
            return Ok(self.ready.pop_front());
        }
        let count = usize::from(fragment.fragment_count);
        if !self.pending.contains_key(&frame_id) {
            if !fragment.keyframe && self.awaiting_keyframe {
                let has_reference = self
                    .pending
                    .range(..frame_id)
                    .any(|(_, partial)| partial.keyframe);
                if !has_reference {
                    if self.pending.is_empty() {
                        self.retire(frame_id, false, Fate::Discarded);
                    } else {
                        // A newer keyframe is on its way and supersedes it.
                        self.stats.stale_fragments += 1;
                    }
                    return Ok(self.ready.pop_front());
                }
            }
            self.pending.insert(
                frame_id,
                Partial {
                    pts_micros: fragment.pts_micros,
                    keyframe: fragment.keyframe,
                    slots: vec![None; count],
                    filled: 0,
                },
            );
        }
        let partial = self.pending.get_mut(&frame_id).expect("partial was just ensured");
        if count != partial.slots.len() {
            return Err(WireError::Invalid("fragment count changed mid-frame"));
        }
        let slot = &mut partial.slots[usize::from(fragment.fragment_index)];
        if slot.is_none() {
            *slot = Some(fragment.payload);
            partial.filled += 1;
        }
        self.drain();
        Ok(self.ready.pop_front())
    }

    /// Hand out, hold, or give up on frames from the oldest pending one.
    fn drain(&mut self) {
        while let Some((&frame_id, head)) = self.pending.first_key_value() {
            if head.complete() {
                let chained = !self.awaiting_keyframe
                    && self
                        .horizon
                        .is_some_and(|newest| newest.checked_add(1) == Some(frame_id));
                if head.keyframe || chained {
                    self.deliver_head();
                } else {
                    self.pending.pop_first();
                    self.retire(frame_id, false, Fate::Discarded);
                    self.lose_reference();
                }
                continue;
            }
            let mut newer = self.pending.values().skip(1);
            let superseded = if head.keyframe {
                newer.any(|partial| partial.keyframe && partial.complete())
            } else {
                newer.any(Partial::complete)
            };
            if !superseded && self.pending.len() <= MAX_PENDING_FRAMES {
                break;
            }
            let keyframe = head.keyframe;
            self.pending.pop_first();
            self.retire(frame_id, keyframe, Fate::Lost);
            self.lose_reference();
        }
    }

    fn deliver_head(&mut self) {
        let (frame_id, done) = self.pending.pop_first().expect("head exists");
        self.retire(frame_id, done.keyframe, Fate::Delivered);
        self.stats.frames_complete += 1;
        if done.keyframe {
            self.awaiting_keyframe = false;
            self.keyframe_request_pending = false;
            self.last_completed_keyframe_id = Some(frame_id);
            self.keyframe_ack_pending = Some(frame_id);
        }
        let mut data = Vec::with_capacity(
            done.slots
                .iter()
                .map(|s| s.as_ref().map_or(0, Vec::len))
                .sum(),
        );
        for slot in done.slots {
            data.extend_from_slice(&slot.expect("all slots filled"));
        }
        self.ready.push_back(AssembledFrame {
            frame_id,
            pts_micros: done.pts_micros,
            keyframe: done.keyframe,
            data,
        });
    }

    /// Advance the horizon to `frame_id`. Ids skipped on the way count as
    /// lost only when they cut a decodable stream: not while already waiting
    /// for a keyframe, and not when a keyframe follows them (the host skips
    /// deltas it knows are undecodable and accounts for them itself).
    fn retire(&mut self, frame_id: u64, keyframe: bool, fate: Fate) {
        if !self.awaiting_keyframe
            && !keyframe
            && let Some(newest) = self.horizon
        {
            self.stats.frames_dropped += frame_id.saturating_sub(newest).saturating_sub(1);
        }
        match fate {
            Fate::Delivered => {}
            Fate::Lost => self.stats.frames_dropped += 1,
            Fate::Discarded => self.stats.frames_discarded += 1,
        }
        self.horizon = Some(self.horizon.map_or(frame_id, |old| old.max(frame_id)));
    }

    fn lose_reference(&mut self) {
        if !self.awaiting_keyframe {
            self.awaiting_keyframe = true;
            self.keyframe_request_pending = true;
        }
    }
}

/// Viewer → host receive report, sent about once a second. Layout after the
/// tag byte:
///
/// ```text
/// u32 interval_millis | u32 frames_complete | u32 frames_dropped |
/// u32 stale_fragments | u32 keyframes_seen |
/// [u8 extension_version=1 | u64 report_id | u32 inflight_frames |
///  u32 decode_dropped | u32 render_dropped | u32 queue_dropped |
///  u32 decode_latency_micros | u32 rtt_micros]
/// ```
///
/// The first 20 payload bytes are the original feedback layout. New
/// viewers append the extension; old hosts intentionally ignore trailing
/// bytes, while new hosts accept both layouts. `rtt_micros == 0` means no
/// sample is available.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Feedback {
    pub interval_millis: u32,
    pub frames_complete: u32,
    pub frames_dropped: u32,
    pub stale_fragments: u32,
    pub keyframes_seen: u32,
    pub report_id: u64,
    pub inflight_frames: u32,
    pub decode_dropped: u32,
    pub render_dropped: u32,
    pub queue_dropped: u32,
    pub decode_latency_micros: u32,
    pub rtt_micros: Option<u32>,
}

impl Feedback {
    const EXTENSION_VERSION: u8 = 1;
    const LEGACY_ENCODED_LEN: usize = 21;
    const EXTENSION_ENCODED_LEN: usize = 1 + 8 + 6 * 4;

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(Self::LEGACY_ENCODED_LEN + Self::EXTENSION_ENCODED_LEN);
        out.push(TAG_FEEDBACK);
        out.extend_from_slice(&self.interval_millis.to_be_bytes());
        out.extend_from_slice(&self.frames_complete.to_be_bytes());
        out.extend_from_slice(&self.frames_dropped.to_be_bytes());
        out.extend_from_slice(&self.stale_fragments.to_be_bytes());
        out.extend_from_slice(&self.keyframes_seen.to_be_bytes());
        out.push(Self::EXTENSION_VERSION);
        out.extend_from_slice(&self.report_id.to_be_bytes());
        out.extend_from_slice(&self.inflight_frames.to_be_bytes());
        out.extend_from_slice(&self.decode_dropped.to_be_bytes());
        out.extend_from_slice(&self.render_dropped.to_be_bytes());
        out.extend_from_slice(&self.queue_dropped.to_be_bytes());
        out.extend_from_slice(&self.decode_latency_micros.to_be_bytes());
        out.extend_from_slice(&self.rtt_micros.unwrap_or(0).to_be_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        let mut r = Reader::new(bytes);
        if r.u8()? != TAG_FEEDBACK {
            return Err(WireError::Invalid("not a feedback datagram"));
        }
        let mut feedback = Self {
            interval_millis: r.u32()?,
            frames_complete: r.u32()?,
            frames_dropped: r.u32()?,
            stale_fragments: r.u32()?,
            keyframes_seen: r.u32()?,
            ..Self::default()
        };
        if r.is_empty() {
            return Ok(feedback);
        }
        let mut extension = Reader::new(r.rest());
        if extension.u8()? != Self::EXTENSION_VERSION {
            return Ok(feedback);
        }
        feedback.report_id = extension.u64()?;
        feedback.inflight_frames = extension.u32()?;
        feedback.decode_dropped = extension.u32()?;
        feedback.render_dropped = extension.u32()?;
        feedback.queue_dropped = extension.u32()?;
        feedback.decode_latency_micros = extension.u32()?;
        feedback.rtt_micros = match extension.u32()? {
            0 => None,
            sample => Some(sample),
        };
        Ok(feedback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Datagram;

    fn assemble_all(
        reassembler: &mut Reassembler,
        fragments: Vec<VideoFragment>,
    ) -> Option<AssembledFrame> {
        let mut out = None;
        for fragment in fragments {
            if let Some(frame) = reassembler.accept(fragment).unwrap() {
                out = Some(frame);
            }
        }
        out
    }

    fn ready_ids(reassembler: &mut Reassembler, first: Option<AssembledFrame>) -> Vec<u64> {
        first
            .into_iter()
            .chain(std::iter::from_fn(|| reassembler.next_ready()))
            .map(|frame| frame.frame_id)
            .collect()
    }

    #[test]
    fn fragment_and_reassemble_round_trip() {
        let data: Vec<u8> = (0..5000).map(|i| (i % 251) as u8).collect();
        let fragments = Fragmenter::default()
            .fragment(7, 1_000_000, true, &data)
            .unwrap();
        assert!(fragments.len() > 1);
        assert!(
            fragments
                .iter()
                .all(|f| f.encode().len() <= MAX_DATAGRAM_LEN)
        );

        // Deliver out of order through the full datagram codec.
        let mut shuffled = fragments.clone();
        shuffled.reverse();
        let mut reassembler = Reassembler::new();
        let mut got = None;
        for fragment in shuffled {
            let decoded = match Datagram::decode(&fragment.encode()).unwrap() {
                Datagram::Video(v) => v,
                other => panic!("unexpected {other:?}"),
            };
            if let Some(frame) = reassembler.accept(decoded).unwrap() {
                got = Some(frame);
            }
        }
        let frame = got.expect("frame completes");
        assert_eq!(frame.frame_id, 7);
        assert_eq!(frame.pts_micros, 1_000_000);
        assert!(frame.keyframe);
        assert_eq!(frame.data, data);
        assert_eq!(reassembler.stats().frames_complete, 1);
    }

    #[test]
    fn encode_frame_into_matches_per_fragment_encoding() {
        let data: Vec<u8> = (0..4000).map(|i| (i % 251) as u8).collect();
        let fragmenter = Fragmenter::new(1350);
        let expected: Vec<Vec<u8>> = fragmenter
            .fragment(9, 33, false, &data)
            .unwrap()
            .iter()
            .map(VideoFragment::encode)
            .collect();
        let mut buffer = vec![0xEE; 3];
        let layout = fragmenter
            .encode_frame_into(9, 33, false, &data, &mut buffer)
            .unwrap();
        assert_eq!(layout.len(), expected.len());
        let got: Vec<&[u8]> = layout.ranges().map(|range| &buffer[range]).collect();
        assert_eq!(got, expected.iter().map(Vec::as_slice).collect::<Vec<_>>());
        assert!(got.iter().all(|datagram| datagram.len() <= 1350));
        assert_eq!(buffer[..3], [0xEE; 3], "appends, never clobbers");
        let mut single = Vec::new();
        fragmenter.fragment(9, 33, false, &data).unwrap()[0].encode_into(&mut single);
        assert_eq!(single, expected[0]);
    }

    #[test]
    fn a_newer_keyframe_supersedes_the_partial_one() {
        let fragmenter = Fragmenter::new(100);
        let old = fragmenter.fragment(1, 10, true, &[1u8; 300]).unwrap();
        let new = fragmenter.fragment(2, 20, true, &[2u8; 150]).unwrap();

        let mut reassembler = Reassembler::new();
        // Only part of frame 1 arrives, then all of frame 2.
        assert!(reassembler.accept(old[0].clone()).unwrap().is_none());
        let frame = assemble_all(&mut reassembler, new).expect("frame 2 completes");
        assert_eq!(frame.frame_id, 2);
        assert_eq!(reassembler.stats().frames_dropped, 1);

        // A late fragment of frame 1 is stale, not a restart.
        assert!(reassembler.accept(old[1].clone()).unwrap().is_none());
        assert_eq!(reassembler.stats().stale_fragments, 1);
    }

    #[test]
    fn a_newer_complete_delta_gives_up_on_a_partial_delta() {
        let fragmenter = Fragmenter::new(100);
        let mut reassembler = Reassembler::new();
        let key = fragmenter.fragment(1, 0, true, &[1; 50]).unwrap();
        assert_eq!(assemble_all(&mut reassembler, key).unwrap().frame_id, 1);
        let torn = fragmenter.fragment(2, 1, false, &[2; 300]).unwrap();
        let next = fragmenter.fragment(3, 2, false, &[3; 50]).unwrap();
        assert!(reassembler.accept(torn[0].clone()).unwrap().is_none());
        assert!(assemble_all(&mut reassembler, next).is_none());
        assert!(reassembler.awaiting_keyframe());
        assert!(reassembler.take_keyframe_request());
        let stats = reassembler.stats();
        assert_eq!((stats.frames_dropped, stats.frames_discarded), (1, 1));
        assert_eq!(reassembler.inflight_frames(), 0);
    }

    #[test]
    fn deltas_wait_behind_an_incomplete_keyframe_until_its_retransmit() {
        let fragmenter = Fragmenter::new(100);
        let key = fragmenter.fragment(10, 0, true, &[1; 234]).unwrap();
        assert_eq!(key.len(), 3);
        let mut reassembler = Reassembler::new();
        // The keyframe's last fragment is lost; the deltas behind it arrive.
        assert!(reassembler.accept(key[0].clone()).unwrap().is_none());
        assert!(reassembler.accept(key[1].clone()).unwrap().is_none());
        for id in 11..=13 {
            let delta = fragmenter.fragment(id, id, false, &[2; 120]).unwrap();
            assert!(assemble_all(&mut reassembler, delta).is_none());
        }
        assert!(
            !reassembler.take_keyframe_request(),
            "a keyframe is already on its way"
        );
        assert_eq!(reassembler.inflight_frames(), 4);

        // The host's retransmit of the same keyframe fills the hole, and the
        // held deltas follow it out in order.
        let first = reassembler.accept(key[2].clone()).unwrap();
        assert_eq!(ready_ids(&mut reassembler, first), [10, 11, 12, 13]);
        assert_eq!(reassembler.take_keyframe_ack(), Some(10));
        assert_eq!(reassembler.stats().frames_dropped, 0);
        assert!(!reassembler.awaiting_keyframe());
    }

    #[test]
    fn a_stray_delta_does_not_abandon_the_recovery_keyframe() {
        let fragmenter = Fragmenter::new(100);
        let mut reassembler = Reassembler::new();
        let first = fragmenter.fragment(1, 0, true, &[1; 20]).unwrap();
        assert_eq!(assemble_all(&mut reassembler, first).unwrap().frame_id, 1);
        // Frame 2 is lost; 3 completes, so the reference is gone.
        let gapped = fragmenter.fragment(3, 1, false, &[2; 20]).unwrap();
        assert!(assemble_all(&mut reassembler, gapped).is_none());
        assert!(reassembler.take_keyframe_request());
        // The recovery keyframe starts; a delta older than it straggles in.
        let recovery = fragmenter.fragment(6, 2, true, &[3; 150]).unwrap();
        assert_eq!(recovery.len(), 2);
        assert!(reassembler.accept(recovery[0].clone()).unwrap().is_none());
        let stray = fragmenter.fragment(5, 3, false, &[4; 20]).unwrap();
        assert!(assemble_all(&mut reassembler, stray).is_none());
        let after = fragmenter.fragment(7, 4, false, &[5; 20]).unwrap();
        assert!(assemble_all(&mut reassembler, after).is_none());
        let first = reassembler.accept(recovery[1].clone()).unwrap();
        assert_eq!(ready_ids(&mut reassembler, first), [6, 7]);
    }

    #[test]
    fn keyframe_requests_fire_once_per_loss_then_back_off() {
        let fragmenter = Fragmenter::new(100);
        let mut reassembler = Reassembler::new();
        let ms = Duration::from_millis;
        let first = fragmenter.fragment(1, 0, true, &[1; 20]).unwrap();
        assert!(assemble_all(&mut reassembler, first).is_some());
        assert!(!reassembler.poll_keyframe_request(ms(0), None));

        // Frame 2 never arrives: one request, then silence while deltas keep
        // coming, however many there are.
        let mut requests = 0;
        for id in 3..60_u64 {
            let delta = fragmenter.fragment(id, id, false, &[2; 20]).unwrap();
            assert!(assemble_all(&mut reassembler, delta).is_none());
            if reassembler.poll_keyframe_request(ms(16 * id), Some(ms(40))) {
                requests += 1;
            }
        }
        // The loss at 48 ms, then one repeat per 350 ms until 944 ms.
        assert_eq!(requests, 3);
        // A slow path stretches the repeat to two round trips.
        assert!(!reassembler.poll_keyframe_request(ms(1_300), Some(ms(400))));
        assert!(reassembler.poll_keyframe_request(ms(1_760), Some(ms(400))));
    }

    #[test]
    fn aged_partial_can_be_abandoned_for_keyframe_recovery() {
        let fragmenter = Fragmenter::new(100);
        let old = fragmenter.fragment(7, 0, true, &[1; 200]).unwrap();
        let next = fragmenter.fragment(8, 1, true, &[2; 200]).unwrap();
        let mut reassembler = Reassembler::new();
        assert!(reassembler.accept(old[0].clone()).unwrap().is_none());
        assert!(reassembler.abandon_inflight());
        assert!(reassembler.take_keyframe_request());
        assert!(reassembler.accept(old[1].clone()).unwrap().is_none());
        assert_eq!(assemble_all(&mut reassembler, next).unwrap().frame_id, 8);
        assert_eq!(reassembler.stats().frames_dropped, 1);
    }

    #[test]
    fn whole_frame_gap_gates_deltas_until_keyframe() {
        let fragmenter = Fragmenter::new(100);
        let mut reassembler = Reassembler::new();
        let first = fragmenter.fragment(1, 0, true, &[1; 20]).unwrap();
        assert_eq!(assemble_all(&mut reassembler, first).unwrap().frame_id, 1);
        let gapped_delta = fragmenter.fragment(3, 1, false, &[2; 20]).unwrap();
        assert!(assemble_all(&mut reassembler, gapped_delta).is_none());
        assert!(reassembler.take_keyframe_request());
        let recovery = fragmenter.fragment(4, 2, true, &[3; 20]).unwrap();
        assert_eq!(
            assemble_all(&mut reassembler, recovery).unwrap().frame_id,
            4
        );
    }

    #[test]
    fn duplicate_fragments_do_not_double_fill() {
        let fragmenter = Fragmenter::new(100);
        let fragments = fragmenter.fragment(1, 10, true, &[9u8; 150]).unwrap();
        assert_eq!(fragments.len(), 2);
        let mut reassembler = Reassembler::new();
        assert!(reassembler.accept(fragments[0].clone()).unwrap().is_none());
        assert!(reassembler.accept(fragments[0].clone()).unwrap().is_none());
        let frame = reassembler.accept(fragments[1].clone()).unwrap().unwrap();
        assert_eq!(frame.data.len(), 150);
        assert_eq!(reassembler.take_keyframe_ack(), Some(1));
        assert!(reassembler.accept(fragments[0].clone()).unwrap().is_none());
        assert_eq!(reassembler.take_keyframe_ack(), Some(1));
    }

    #[test]
    fn rejects_corrupt_fragments() {
        assert_eq!(
            VideoFragment::decode(&[TAG_VIDEO_FRAGMENT, 0, 0]),
            Err(WireError::Truncated { needed: 9, had: 3 })
        );
        let mut valid = Fragmenter::default()
            .fragment(1, 0, false, &[1, 2, 3])
            .unwrap();
        let mut bytes = valid.remove(0).encode();
        // index >= count
        bytes[18] = 0;
        bytes[19] = 5;
        bytes[20] = 0;
        bytes[21] = 1;
        assert!(VideoFragment::decode(&bytes).is_err());
    }

    #[test]
    fn feedback_round_trips() {
        let feedback = Feedback {
            interval_millis: 1000,
            frames_complete: 58,
            frames_dropped: 2,
            stale_fragments: 5,
            keyframes_seen: 1,
            report_id: 7,
            inflight_frames: 1,
            decode_dropped: 3,
            render_dropped: 4,
            queue_dropped: 5,
            decode_latency_micros: 42_000,
            rtt_micros: Some(31_000),
        };
        match Datagram::decode(&feedback.encode()).unwrap() {
            Datagram::Feedback(got) => assert_eq!(got, feedback),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn legacy_feedback_decodes_with_empty_pressure_signals() {
        let mut legacy = Vec::with_capacity(Feedback::LEGACY_ENCODED_LEN);
        legacy.push(TAG_FEEDBACK);
        for value in [1000_u32, 58, 2, 5, 1] {
            legacy.extend_from_slice(&value.to_be_bytes());
        }
        assert_eq!(
            Feedback::decode(&legacy).unwrap(),
            Feedback {
                interval_millis: 1000,
                frames_complete: 58,
                frames_dropped: 2,
                stale_fragments: 5,
                keyframes_seen: 1,
                ..Feedback::default()
            }
        );
    }
}
