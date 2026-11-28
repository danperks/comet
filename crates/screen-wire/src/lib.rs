//! Zeron's screen-share wire protocol: fixed binary layouts shared by the
//! Rust host/viewer and the Swift iOS viewer (`ScreenWire.swift` mirrors every
//! type here byte for byte — keep them in lock step).
//!
//! Two kinds of traffic, matching the QUIC transport split:
//!
//! - **Datagrams** (unreliable, latest-wins): video fragments, input batches,
//!   and 1 Hz viewer feedback. See [`Datagram`]. Encoded frames larger than a
//!   datagram are split by [`Fragmenter`] and rebuilt by [`Reassembler`].
//! - **Control messages** (reliable, ordered): codec config, keyframe
//!   requests, goodbye/error. See [`ControlMessage`]. The transport frames
//!   them itself (QUIC stream or length-prefixed TCP) — this crate only
//!   defines the message bodies.
//!
//! When no direct path exists, both kinds ride the edge's WebSocket relay
//! instead, tagged by [`RelayFrame`], with whole frames in place of fragments.
//!
//! All integers are big-endian. No serde, no allocation surprises: every
//! layout is written out by hand so the Swift mirror stays trivial.

mod abr;
mod control;
mod input;
mod keyframe;
mod pump;
mod relay;
mod video;

pub use abr::{
    ABR_FLOOR_BPS, AbrController, AbrSettings, AbrSignals, BitrateChangeReason, BitrateUpdate,
};
pub use control::{ControlMessage, WireCodec, WireConfig};
pub use input::{InputBatch, InputEvent, PointerButton, modifiers};
pub use keyframe::{ChainStep, DeltaChain, KEYFRAME_COALESCE_WINDOW, KeyframeAction, KeyframeGate};
pub use pump::InputPump;
pub use relay::{RELAY_VIDEO_HEADER_LEN, RelayFrame, RelayVideoFrame};
pub use video::{
    AssembledFrame, Feedback, FrameDatagrams, Fragmenter, KEYFRAME_REQUEST_INTERVAL, Reassembler,
    ReassemblyStats, VIDEO_FRAGMENT_HEADER_LEN, VideoFragment,
};

use thiserror::Error;

/// Fits inside a single QUIC datagram on any sane path MTU (1200-byte QUIC
/// minimum minus packet overhead), so fragments never get IP-fragmented.
pub const MAX_DATAGRAM_LEN: usize = 1150;

/// Largest video datagram a host sends once its connection reports room for
/// it: under a 1500-byte MTU with IPv6, QUIC and a tunnel header to spare.
/// Receivers size nothing by it, so bigger fragments stay wire-compatible.
pub const MAX_PATH_DATAGRAM_LEN: usize = 1350;

/// The video datagram budget for a connection whose current datagram limit
/// is `max_datagram_size` (quinn's `Connection::max_datagram_size`): never
/// more than the connection can carry, capped at [`MAX_PATH_DATAGRAM_LEN`].
#[must_use]
pub fn datagram_budget(max_datagram_size: Option<usize>) -> usize {
    max_datagram_size.map_or(MAX_DATAGRAM_LEN, |size| size.min(MAX_PATH_DATAGRAM_LEN))
}

/// Upper bound for one reassembled access unit; anything larger is corrupt.
pub const MAX_FRAME_LEN: usize = 8 * 1024 * 1024;

pub const TAG_VIDEO_FRAGMENT: u8 = 1;
pub const TAG_INPUT_BATCH: u8 = 2;
pub const TAG_FEEDBACK: u8 = 3;
pub const TAG_PING: u8 = 4;
pub const TAG_PONG: u8 = 5;
pub const TAG_CONFIG_ACK: u8 = 6;
pub const TAG_INPUT_ACK: u8 = 7;
pub const TAG_KEYFRAME_ACK: u8 = 8;
/// Host → viewer: authoritative cursor position in encoded-frame pixels. A
/// datagram rather than a control message so it is latest-wins at 60 Hz and
/// so viewers that predate it drop an unknown tag instead of closing the
/// control stream.
pub const TAG_CURSOR_POSITION: u8 = 9;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum WireError {
    #[error("datagram truncated: needed {needed} bytes, had {had}")]
    Truncated { needed: usize, had: usize },
    #[error("unknown tag {0}")]
    UnknownTag(u8),
    #[error("invalid field: {0}")]
    Invalid(&'static str),
    #[error("frame too large: {0} bytes")]
    FrameTooLarge(usize),
}

/// Everything that travels on the unreliable datagram path.
#[derive(Debug, Clone, PartialEq)]
pub enum Datagram {
    Video(VideoFragment),
    Input(InputBatch),
    Feedback(Feedback),
    Ping(u64),
    Pong(u64),
    ConfigAck,
    InputAck(u64),
    KeyframeAck(u64),
    /// Where the host's pointer is, in encoded-frame pixels. Controlled
    /// shares hide the system cursor in the video, so this is the only
    /// pointer a controlling viewer can draw.
    CursorPosition {
        x: u32,
        y: u32,
        visible: bool,
    },
}

impl Datagram {
    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        let tag = *bytes
            .first()
            .ok_or(WireError::Truncated { needed: 1, had: 0 })?;
        match tag {
            TAG_VIDEO_FRAGMENT => VideoFragment::decode(bytes).map(Self::Video),
            TAG_INPUT_BATCH => InputBatch::decode(bytes).map(Self::Input),
            TAG_FEEDBACK => Feedback::decode(bytes).map(Self::Feedback),
            TAG_PING | TAG_PONG | TAG_INPUT_ACK | TAG_KEYFRAME_ACK => {
                let mut reader = Reader::new(bytes);
                let tag = reader.u8()?;
                let nonce = reader.u64()?;
                Ok(match tag {
                    TAG_PING => Self::Ping(nonce),
                    TAG_PONG => Self::Pong(nonce),
                    TAG_INPUT_ACK => Self::InputAck(nonce),
                    _ => Self::KeyframeAck(nonce),
                })
            }
            TAG_CONFIG_ACK => Ok(Self::ConfigAck),
            TAG_CURSOR_POSITION => {
                let mut reader = Reader::new(bytes);
                reader.u8()?;
                let cursor = Self::CursorPosition {
                    x: reader.u32()?,
                    y: reader.u32()?,
                    visible: reader.u8()? != 0,
                };
                if !reader.is_empty() {
                    return Err(WireError::Invalid("trailing bytes after cursor position"));
                }
                Ok(cursor)
            }
            other => Err(WireError::UnknownTag(other)),
        }
    }

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Video(fragment) => fragment.encode(),
            Self::Input(batch) => batch.encode(),
            Self::Feedback(feedback) => feedback.encode(),
            Self::Ping(nonce) => probe_datagram(TAG_PING, *nonce),
            Self::Pong(nonce) => probe_datagram(TAG_PONG, *nonce),
            Self::ConfigAck => vec![TAG_CONFIG_ACK],
            Self::InputAck(sequence) => probe_datagram(TAG_INPUT_ACK, *sequence),
            Self::KeyframeAck(frame_id) => probe_datagram(TAG_KEYFRAME_ACK, *frame_id),
            Self::CursorPosition { x, y, visible } => {
                let mut out = Vec::with_capacity(10);
                out.push(TAG_CURSOR_POSITION);
                out.extend_from_slice(&x.to_be_bytes());
                out.extend_from_slice(&y.to_be_bytes());
                out.push(u8::from(*visible));
                out
            }
        }
    }
}

fn probe_datagram(tag: u8, nonce: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(9);
    out.push(tag);
    out.extend_from_slice(&nonce.to_be_bytes());
    out
}

/// Byte-cursor helpers shared by the decoders.
pub(crate) struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        let end = self
            .at
            .checked_add(n)
            .ok_or(WireError::Invalid("length overflow"))?;
        let slice = self.bytes.get(self.at..end).ok_or(WireError::Truncated {
            needed: end,
            had: self.bytes.len(),
        })?;
        self.at = end;
        Ok(slice)
    }

    pub(crate) fn u8(&mut self) -> Result<u8, WireError> {
        Ok(self.take(1)?[0])
    }

    pub(crate) fn u16(&mut self) -> Result<u16, WireError> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into().unwrap()))
    }

    pub(crate) fn u32(&mut self) -> Result<u32, WireError> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub(crate) fn u64(&mut self) -> Result<u64, WireError> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }

    pub(crate) fn f32(&mut self) -> Result<f32, WireError> {
        Ok(f32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub(crate) fn rest(&mut self) -> &'a [u8] {
        let slice = &self.bytes[self.at..];
        self.at = self.bytes.len();
        slice
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.at == self.bytes.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_tag_is_typed() {
        assert_eq!(
            Datagram::decode(&[200, 0, 0]),
            Err(WireError::UnknownTag(200))
        );
        assert_eq!(
            Datagram::decode(&[]),
            Err(WireError::Truncated { needed: 1, had: 0 })
        );
    }

    #[test]
    fn datagram_budget_follows_the_connection_up_to_the_cap() {
        assert_eq!(datagram_budget(None), MAX_DATAGRAM_LEN);
        assert_eq!(datagram_budget(Some(1_162)), 1_162);
        assert_eq!(datagram_budget(Some(1_412)), MAX_PATH_DATAGRAM_LEN);
        // A path that shrank below the default must not be overrun.
        assert_eq!(datagram_budget(Some(1_000)), 1_000);
    }

    #[test]
    fn ping_and_pong_round_trip() {
        for datagram in [
            Datagram::Ping(42),
            Datagram::Pong(u64::MAX),
            Datagram::ConfigAck,
            Datagram::InputAck(7),
            Datagram::KeyframeAck(8),
            Datagram::CursorPosition {
                x: 1920,
                y: 1080,
                visible: true,
            },
        ] {
            assert_eq!(Datagram::decode(&datagram.encode()).unwrap(), datagram);
        }
    }
}
