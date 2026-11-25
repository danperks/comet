//! Video fragments (host → viewer) and feedback (viewer → host).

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

impl VideoFragment {
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(VIDEO_FRAGMENT_HEADER_LEN + self.payload.len());
        out.push(TAG_VIDEO_FRAGMENT);
        out.extend_from_slice(&self.frame_id.to_be_bytes());
        out.extend_from_slice(&self.pts_micros.to_be_bytes());
        out.push(if self.keyframe { FLAG_KEYFRAME } else { 0 });
        out.extend_from_slice(&self.fragment_index.to_be_bytes());
        out.extend_from_slice(&self.fragment_count.to_be_bytes());
        out.extend_from_slice(&self.payload);
        out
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

    pub fn fragment(
        &self,
        frame_id: u64,
        pts_micros: u64,
        keyframe: bool,
        data: &[u8],
    ) -> Result<Vec<VideoFragment>, WireError> {
        if data.is_empty() {
            return Err(WireError::Invalid("empty frame"));
        }
        if data.len() > MAX_FRAME_LEN {
            return Err(WireError::FrameTooLarge(data.len()));
        }
        let count = data.len().div_ceil(self.max_payload);
        let count_u16 = u16::try_from(count).map_err(|_| WireError::FrameTooLarge(data.len()))?;
        Ok(data
            .chunks(self.max_payload)
            .enumerate()
            .map(|(index, chunk)| VideoFragment {
                frame_id,
                pts_micros,
                keyframe,
                fragment_index: index as u16,
                fragment_count: count_u16,
                payload: chunk.to_vec(),
            })
            .collect())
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
    /// Frames abandoned because a newer frame started arriving first.
    pub frames_dropped: u64,
    /// Fragments that belonged to an already-abandoned (older) frame.
    pub stale_fragments: u64,
}

/// Latest-wins reassembly: holds at most one partial frame. A fragment for a
/// newer `frame_id` abandons the partial one — over lossy datagrams the next
/// complete picture matters, never the backlog.
#[derive(Debug)]
pub struct Reassembler {
    partial: Option<Partial>,
    /// Newest frame_id ever completed or abandoned; older fragments are stale.
    horizon: Option<u64>,
    stats: ReassemblyStats,
    awaiting_keyframe: bool,
    keyframe_request_pending: bool,
    last_completed_keyframe_id: Option<u64>,
    keyframe_ack_pending: Option<u64>,
}

#[derive(Debug)]
struct Partial {
    frame_id: u64,
    pts_micros: u64,
    keyframe: bool,
    slots: Vec<Option<Vec<u8>>>,
    filled: usize,
}

impl Default for Reassembler {
    fn default() -> Self {
        Self {
            partial: None,
            horizon: None,
            stats: ReassemblyStats::default(),
            awaiting_keyframe: true,
            keyframe_request_pending: false,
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

    #[must_use]
    pub const fn inflight_frames(&self) -> u32 {
        if self.partial.is_some() { 1 } else { 0 }
    }

    /// Abandon an aged partial frame and advance the horizon so its late
    /// fragments cannot poison the next recovery keyframe.
    pub fn abandon_inflight(&mut self) -> bool {
        let Some(partial) = self.partial.take() else {
            return false;
        };
        self.horizon = Some(
            self.horizon
                .map_or(partial.frame_id, |old| old.max(partial.frame_id)),
        );
        self.stats.frames_dropped = self.stats.frames_dropped.saturating_add(1);
        self.awaiting_keyframe = true;
        self.keyframe_request_pending = true;
        true
    }

    #[must_use]
    pub fn take_keyframe_request(&mut self) -> bool {
        std::mem::take(&mut self.keyframe_request_pending)
    }

    pub fn take_keyframe_ack(&mut self) -> Option<u64> {
        self.keyframe_ack_pending.take()
    }

    /// Feed one fragment; returns a frame when its last fragment lands.
    pub fn accept(&mut self, fragment: VideoFragment) -> Result<Option<AssembledFrame>, WireError> {
        if usize::from(fragment.fragment_count) * MAX_DATAGRAM_LEN > MAX_FRAME_LEN {
            return Err(WireError::FrameTooLarge(
                usize::from(fragment.fragment_count) * MAX_DATAGRAM_LEN,
            ));
        }
        if self
            .horizon
            .is_some_and(|newest| fragment.frame_id <= newest)
        {
            if fragment.keyframe && self.last_completed_keyframe_id == Some(fragment.frame_id) {
                self.keyframe_ack_pending = Some(fragment.frame_id);
            }
            self.stats.stale_fragments += 1;
            return Ok(None);
        }
        let start_new = match &self.partial {
            Some(partial) if partial.frame_id == fragment.frame_id => false,
            Some(partial) if partial.frame_id > fragment.frame_id => {
                self.stats.stale_fragments += 1;
                return Ok(None);
            }
            Some(_) => {
                let abandoned = self.partial.take().expect("partial was present");
                self.horizon = Some(
                    self.horizon
                        .map_or(abandoned.frame_id, |old| old.max(abandoned.frame_id)),
                );
                self.stats.frames_dropped = self.stats.frames_dropped.saturating_add(1);
                self.awaiting_keyframe = true;
                self.keyframe_request_pending = true;
                true
            }
            None => true,
        };
        if start_new {
            if let Some(horizon) = self.horizon
                && fragment.frame_id > horizon.saturating_add(1)
            {
                self.stats.frames_dropped = self
                    .stats
                    .frames_dropped
                    .saturating_add(fragment.frame_id - horizon - 1);
                self.awaiting_keyframe = true;
                self.keyframe_request_pending = true;
            }
            if self.awaiting_keyframe && !fragment.keyframe {
                self.horizon = Some(fragment.frame_id);
                self.stats.frames_dropped = self.stats.frames_dropped.saturating_add(1);
                self.keyframe_request_pending = true;
                return Ok(None);
            }
            if fragment.keyframe {
                self.awaiting_keyframe = false;
                self.keyframe_request_pending = false;
            }
            self.partial = Some(Partial {
                frame_id: fragment.frame_id,
                pts_micros: fragment.pts_micros,
                keyframe: fragment.keyframe,
                slots: vec![None; usize::from(fragment.fragment_count)],
                filled: 0,
            });
        }
        let partial = self.partial.as_mut().expect("partial was just ensured");
        if usize::from(fragment.fragment_count) != partial.slots.len() {
            return Err(WireError::Invalid("fragment count changed mid-frame"));
        }
        let slot = &mut partial.slots[usize::from(fragment.fragment_index)];
        if slot.is_none() {
            *slot = Some(fragment.payload);
            partial.filled += 1;
        }
        if partial.filled < partial.slots.len() {
            return Ok(None);
        }
        let done = self.partial.take().expect("partial is complete");
        self.horizon = Some(done.frame_id);
        self.stats.frames_complete += 1;
        if done.keyframe {
            self.last_completed_keyframe_id = Some(done.frame_id);
            self.keyframe_ack_pending = Some(done.frame_id);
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
        Ok(Some(AssembledFrame {
            frame_id: done.frame_id,
            pts_micros: done.pts_micros,
            keyframe: done.keyframe,
            data,
        }))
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
    fn newer_frame_abandons_the_partial_one() {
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
    fn aged_partial_can_be_abandoned_for_keyframe_recovery() {
        let fragmenter = Fragmenter::new(100);
        let old = fragmenter.fragment(7, 0, true, &[1; 200]).unwrap();
        let next = fragmenter.fragment(8, 1, true, &[2; 200]).unwrap();
        let mut reassembler = Reassembler::new();
        assert!(reassembler.accept(old[0].clone()).unwrap().is_none());
        assert!(reassembler.abandon_inflight());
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
