//! Framing on the edge relay (`wss://…/screen/{session}/ws`), the fallback
//! when a viewer cannot reach the host directly. One WebSocket binary message
//! per frame, a tag byte first:
//!
//! ```text
//! 0x01 | ControlMessage body           both ways
//! 0x02 | Datagram                      both ways (input, feedback, ping/pong, cursor)
//! 0x03 | u64 frame_id | u64 pts_micros | u8 flags | u8 codec | u32 width | u32 height | Annex-B
//!                                      host → viewers: one whole access unit
//! 0x10 | u32 viewer_count              relay room → host only
//! ```
//!
//! The socket is reliable and ordered, so video is never fragmented here.

use crate::{ControlMessage, Datagram, MAX_FRAME_LEN, Reader, WireCodec, WireError};

pub const RELAY_CONTROL: u8 = 0x01;
pub const RELAY_DATAGRAM: u8 = 0x02;
pub const RELAY_VIDEO: u8 = 0x03;
pub const RELAY_PRESENCE: u8 = 0x10;

/// Tag + frame_id + pts + flags + codec + width + height.
pub const RELAY_VIDEO_HEADER_LEN: usize = 1 + 8 + 8 + 1 + 1 + 4 + 4;

const FLAG_KEYFRAME: u8 = 1;

/// One encoded access unit as the relay carries it, with what a decoder
/// needs to notice a change of stream without waiting for the next config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayVideoFrame {
    pub frame_id: u64,
    pub pts_micros: u64,
    pub keyframe: bool,
    pub codec: WireCodec,
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RelayFrame {
    Control(ControlMessage),
    Datagram(Datagram),
    Video(RelayVideoFrame),
    /// How many viewers the relay room holds; the host streams only while
    /// this is above zero.
    Presence {
        viewers: u32,
    },
}

impl RelayFrame {
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Control(message) => tagged(RELAY_CONTROL, &message.encode()),
            Self::Datagram(datagram) => tagged(RELAY_DATAGRAM, &datagram.encode()),
            Self::Video(frame) => {
                let mut out = Vec::with_capacity(RELAY_VIDEO_HEADER_LEN + frame.data.len());
                out.push(RELAY_VIDEO);
                out.extend_from_slice(&frame.frame_id.to_be_bytes());
                out.extend_from_slice(&frame.pts_micros.to_be_bytes());
                out.push(if frame.keyframe { FLAG_KEYFRAME } else { 0 });
                out.push(frame.codec.to_wire());
                out.extend_from_slice(&frame.width.to_be_bytes());
                out.extend_from_slice(&frame.height.to_be_bytes());
                out.extend_from_slice(&frame.data);
                out
            }
            Self::Presence { viewers } => {
                let mut out = Vec::with_capacity(5);
                out.push(RELAY_PRESENCE);
                out.extend_from_slice(&viewers.to_be_bytes());
                out
            }
        }
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        let (&tag, body) = bytes
            .split_first()
            .ok_or(WireError::Truncated { needed: 1, had: 0 })?;
        match tag {
            RELAY_CONTROL => ControlMessage::decode(body).map(Self::Control),
            RELAY_DATAGRAM => Datagram::decode(body).map(Self::Datagram),
            RELAY_VIDEO => {
                if body.len() > MAX_FRAME_LEN + RELAY_VIDEO_HEADER_LEN {
                    return Err(WireError::FrameTooLarge(body.len()));
                }
                let mut r = Reader::new(body);
                let frame_id = r.u64()?;
                let pts_micros = r.u64()?;
                let flags = r.u8()?;
                let codec = WireCodec::from_wire(r.u8()?)?;
                let width = r.u32()?;
                let height = r.u32()?;
                let data = r.rest();
                if data.is_empty() {
                    return Err(WireError::Invalid("empty frame"));
                }
                Ok(Self::Video(RelayVideoFrame {
                    frame_id,
                    pts_micros,
                    keyframe: flags & FLAG_KEYFRAME != 0,
                    codec,
                    width,
                    height,
                    data: data.to_vec(),
                }))
            }
            RELAY_PRESENCE => {
                let mut r = Reader::new(body);
                let viewers = r.u32()?;
                if !r.is_empty() {
                    return Err(WireError::Invalid("trailing bytes after presence"));
                }
                Ok(Self::Presence { viewers })
            }
            other => Err(WireError::UnknownTag(other)),
        }
    }
}

fn tagged(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + body.len());
    out.push(tag);
    out.extend_from_slice(body);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Feedback, InputBatch, InputEvent, WireConfig};

    #[test]
    fn every_relay_frame_round_trips() {
        for frame in [
            RelayFrame::Control(ControlMessage::Hello {
                token: "tok".into(),
            }),
            RelayFrame::Control(ControlMessage::Config(WireConfig {
                codec: WireCodec::H264,
                width: 1920,
                height: 1080,
                fps: 30,
                parameter_sets: vec![vec![0x67, 1], vec![0x68, 2]],
            })),
            RelayFrame::Datagram(Datagram::Input(InputBatch {
                sequence: 3,
                events: vec![InputEvent::PointerMove { x: 0.5, y: 0.25 }],
            })),
            RelayFrame::Datagram(Datagram::Feedback(Feedback {
                report_id: 9,
                keyframes_seen: 1,
                ..Feedback::default()
            })),
            RelayFrame::Datagram(Datagram::Ping(7)),
            RelayFrame::Video(RelayVideoFrame {
                frame_id: 42,
                pts_micros: 1_000_000,
                keyframe: true,
                codec: WireCodec::Hevc,
                width: 3456,
                height: 2234,
                // Far past one datagram: the relay never fragments.
                data: vec![0xAB; 64 * 1024],
            }),
            RelayFrame::Presence { viewers: 2 },
        ] {
            assert_eq!(RelayFrame::decode(&frame.encode()).unwrap(), frame);
        }
    }

    #[test]
    fn the_layout_is_the_documented_one() {
        assert_eq!(
            RelayFrame::Presence { viewers: 258 }.encode(),
            [0x10, 0, 0, 1, 2]
        );
        assert_eq!(
            RelayFrame::Datagram(Datagram::Ping(1)).encode(),
            [0x02, 4, 0, 0, 0, 0, 0, 0, 0, 1]
        );
        let hello = RelayFrame::Control(ControlMessage::Hello { token: "ab".into() }).encode();
        assert_eq!(hello, [0x01, 5, b'a', b'b']);
        let video = RelayFrame::Video(RelayVideoFrame {
            frame_id: 1,
            pts_micros: 2,
            keyframe: true,
            codec: WireCodec::H264,
            width: 3,
            height: 4,
            data: vec![9],
        })
        .encode();
        assert_eq!(video.len(), RELAY_VIDEO_HEADER_LEN + 1);
        assert_eq!(&video[..2], &[0x03, 0]);
        assert_eq!(&video[17..19], &[1, 1]);
        assert_eq!(video[RELAY_VIDEO_HEADER_LEN], 9);
    }

    #[test]
    fn malformed_relay_frames_are_typed() {
        assert_eq!(
            RelayFrame::decode(&[]),
            Err(WireError::Truncated { needed: 1, had: 0 })
        );
        assert_eq!(
            RelayFrame::decode(&[0x7f]),
            Err(WireError::UnknownTag(0x7f))
        );
        assert!(RelayFrame::decode(&[0x10, 0, 0, 1]).is_err());
        assert!(RelayFrame::decode(&[0x10, 0, 0, 0, 1, 0]).is_err());
        let mut empty_video = vec![0x03];
        empty_video.extend_from_slice(&[0; RELAY_VIDEO_HEADER_LEN - 1]);
        empty_video[18] = 1;
        assert!(RelayFrame::decode(&empty_video).is_err());
    }
}
