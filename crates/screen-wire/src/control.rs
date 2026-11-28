//! Control messages for the reliable stream. The transport frames each
//! message (QUIC stream chunking or a length prefix on TCP); these are just
//! the bodies.

use crate::{Reader, WireError};

const KIND_CONFIG: u8 = 1;
const KIND_GOODBYE: u8 = 2;
const KIND_ERROR: u8 = 3;
const KIND_KEYFRAME_REQUEST: u8 = 4;
const KIND_HELLO: u8 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireCodec {
    H264,
    Hevc,
}

impl WireCodec {
    pub(crate) fn to_wire(self) -> u8 {
        match self {
            Self::H264 => 1,
            Self::Hevc => 2,
        }
    }

    pub(crate) fn from_wire(value: u8) -> Result<Self, WireError> {
        match value {
            1 => Ok(Self::H264),
            2 => Ok(Self::Hevc),
            _ => Err(WireError::Invalid("unknown codec")),
        }
    }
}

/// Decoder bootstrap: codec, dimensions, and out-of-band parameter sets
/// (SPS/PPS for H.264, VPS/SPS/PPS for HEVC), each without start codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WireConfig {
    pub codec: WireCodec,
    pub width: u32,
    pub height: u32,
    pub fps: u16,
    pub parameter_sets: Vec<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlMessage {
    Config(WireConfig),
    Goodbye,
    Error(String),
    /// Viewer asks the host to force an IDR — sent on attach and after a
    /// stretch of undecodable frames.
    KeyframeRequest,
    /// Viewer → host over the edge relay, first thing: the session token from
    /// the SDP. The relay room only checks the edge bearer; the host checks
    /// this before it sends a byte of video. Direct links authenticate in
    /// their own handshake instead.
    Hello {
        token: String,
    },
}

impl ControlMessage {
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Config(config) => {
                let mut out = Vec::with_capacity(16);
                out.push(KIND_CONFIG);
                out.push(config.codec.to_wire());
                out.extend_from_slice(&config.width.to_be_bytes());
                out.extend_from_slice(&config.height.to_be_bytes());
                out.extend_from_slice(&config.fps.to_be_bytes());
                out.push(config.parameter_sets.len().min(usize::from(u8::MAX)) as u8);
                for set in config.parameter_sets.iter().take(usize::from(u8::MAX)) {
                    let len = set.len().min(usize::from(u16::MAX)) as u16;
                    out.extend_from_slice(&len.to_be_bytes());
                    out.extend_from_slice(&set[..usize::from(len)]);
                }
                out
            }
            Self::Goodbye => vec![KIND_GOODBYE],
            Self::Error(text) => {
                let mut out = Vec::with_capacity(1 + text.len());
                out.push(KIND_ERROR);
                out.extend_from_slice(text.as_bytes());
                out
            }
            Self::KeyframeRequest => vec![KIND_KEYFRAME_REQUEST],
            Self::Hello { token } => {
                let mut out = Vec::with_capacity(1 + token.len());
                out.push(KIND_HELLO);
                out.extend_from_slice(token.as_bytes());
                out
            }
        }
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        let mut r = Reader::new(bytes);
        match r.u8()? {
            KIND_CONFIG => {
                let codec = WireCodec::from_wire(r.u8()?)?;
                let width = r.u32()?;
                let height = r.u32()?;
                let fps = r.u16()?;
                let count = r.u8()?;
                let mut parameter_sets = Vec::with_capacity(usize::from(count));
                for _ in 0..count {
                    let len = usize::from(r.u16()?);
                    parameter_sets.push(r.take(len)?.to_vec());
                }
                if !r.is_empty() {
                    return Err(WireError::Invalid("trailing bytes after config"));
                }
                Ok(Self::Config(WireConfig {
                    codec,
                    width,
                    height,
                    fps,
                    parameter_sets,
                }))
            }
            KIND_GOODBYE => Ok(Self::Goodbye),
            KIND_ERROR => Ok(Self::Error(String::from_utf8_lossy(r.rest()).into_owned())),
            KIND_KEYFRAME_REQUEST => Ok(Self::KeyframeRequest),
            KIND_HELLO => Ok(Self::Hello {
                token: String::from_utf8(r.rest().to_vec())
                    .map_err(|_| WireError::Invalid("hello token is not utf-8"))?,
            }),
            _ => Err(WireError::Invalid("unknown control kind")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trips() {
        let message = ControlMessage::Config(WireConfig {
            codec: WireCodec::Hevc,
            width: 3456,
            height: 2234,
            fps: 60,
            parameter_sets: vec![vec![0x40, 1], vec![0x42, 2], vec![0x44, 3]],
        });
        assert_eq!(ControlMessage::decode(&message.encode()).unwrap(), message);
    }

    #[test]
    fn simple_messages_round_trip() {
        for message in [
            ControlMessage::Goodbye,
            ControlMessage::KeyframeRequest,
            ControlMessage::Error("unauthorized".into()),
            ControlMessage::Hello {
                token: "tok-secret".into(),
            },
        ] {
            assert_eq!(ControlMessage::decode(&message.encode()).unwrap(), message);
        }
    }

    #[test]
    fn truncated_config_fails() {
        let message = ControlMessage::Config(WireConfig {
            codec: WireCodec::H264,
            width: 1920,
            height: 1080,
            fps: 30,
            parameter_sets: vec![vec![1, 2, 3]],
        });
        let bytes = message.encode();
        assert!(ControlMessage::decode(&bytes[..bytes.len() - 1]).is_err());
    }
}
