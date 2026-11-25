//! Length-prefixed Annex-B over a direct TCP socket (not DeviceRoom).
//!
//! This fallback is plaintext, so both ends refuse it off private networks
//! ([`tcp_fallback_allowed`]); anything else must ride QUIC.

use std::io::{self, ErrorKind};
use std::net::IpAddr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use zeron_capture::{EncodedVideoFrame, VideoCodec, VideoConfig};

/// Handshake magic. Wire contract shared with the iOS viewer (which sends
/// the same bytes first on QUIC too); do not rename.
pub const MAGIC: &[u8; 8] = b"COMETSCR";
pub const KIND_CONFIG: u8 = 1;
pub const KIND_FRAME: u8 = 2;
pub const KIND_GOODBYE: u8 = 3;
pub const KIND_ERROR: u8 = 4;
const MAX_PAYLOAD: usize = 8 * 1024 * 1024;

/// Whether the plaintext TCP fallback may run to or from `ip`: loopback,
/// RFC 1918, CGNAT/Tailscale (100.64/10), IPv6 ULA (fc00::/7) and IPv6
/// link-local (fe80::/10). Video and the session token never cross the open
/// internet unencrypted.
pub fn tcp_fallback_allowed(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_loopback() || v4.is_private() || (a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return tcp_fallback_allowed(IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            v6.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

/// Wire name for a codec, shared by this socket protocol and the JSON
/// snapshot/watch payloads.
pub(crate) fn codec_name(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264 => "h264",
        VideoCodec::Hevc => "hevc",
    }
}

pub(crate) fn codec_from_name(name: &str) -> Option<VideoCodec> {
    match name {
        "h264" => Some(VideoCodec::H264),
        "hevc" => Some(VideoCodec::Hevc),
        _ => None,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireVideoConfig {
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: u16,
    pub parameter_sets: Vec<String>,
}

impl From<&VideoConfig> for WireVideoConfig {
    fn from(config: &VideoConfig) -> Self {
        Self {
            codec: codec_name(config.codec).into(),
            width: config.width,
            height: config.height,
            fps: config.fps,
            parameter_sets: config
                .parameter_sets
                .iter()
                .map(|set| BASE64.encode(set))
                .collect(),
        }
    }
}

impl TryFrom<WireVideoConfig> for VideoConfig {
    type Error = io::Error;

    fn try_from(wire: WireVideoConfig) -> Result<Self, Self::Error> {
        let codec = codec_from_name(&wire.codec).ok_or_else(|| {
            io::Error::new(
                ErrorKind::InvalidData,
                format!("unknown screen codec {:?}", wire.codec),
            )
        })?;
        let parameter_sets = wire
            .parameter_sets
            .iter()
            .map(|set| {
                BASE64
                    .decode(set.as_bytes())
                    .map_err(|e| io::Error::new(ErrorKind::InvalidData, e))
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            codec,
            width: wire.width,
            height: wire.height,
            fps: wire.fps,
            parameter_sets,
        })
    }
}

#[derive(Debug, Clone)]
pub enum MediaMessage {
    Config(VideoConfig),
    Frame(EncodedVideoFrame),
    Goodbye,
    Error(String),
}

pub async fn write_handshake<W: AsyncWrite + Unpin>(writer: &mut W, token: &str) -> io::Result<()> {
    writer.write_all(MAGIC).await?;
    let bytes = token.as_bytes();
    writer
        .write_u32(u32::try_from(bytes.len()).unwrap_or(0))
        .await?;
    writer.write_all(bytes).await?;
    writer.flush().await
}

pub async fn read_handshake<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<String> {
    let mut magic = [0u8; 8];
    reader.read_exact(&mut magic).await?;
    if &magic != MAGIC {
        return Err(io::Error::new(ErrorKind::InvalidData, "bad screen magic"));
    }
    let len = reader.read_u32().await? as usize;
    if len == 0 || len > 128 {
        return Err(io::Error::new(ErrorKind::InvalidData, "bad token length"));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    String::from_utf8(buf).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))
}

pub async fn write_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &MediaMessage,
) -> io::Result<()> {
    match message {
        MediaMessage::Config(config) => {
            let body = serde_json::to_vec(&WireVideoConfig::from(config))
                .map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
            write_raw(writer, KIND_CONFIG, &body).await
        }
        MediaMessage::Frame(frame) => {
            let mut body = Vec::with_capacity(17 + frame.data.len());
            body.extend_from_slice(&frame.frame_id.to_be_bytes());
            body.extend_from_slice(&frame.pts_micros.to_be_bytes());
            body.push(u8::from(frame.keyframe));
            body.extend_from_slice(&frame.data);
            write_raw(writer, KIND_FRAME, &body).await
        }
        MediaMessage::Goodbye => write_raw(writer, KIND_GOODBYE, &[]).await,
        MediaMessage::Error(text) => write_raw(writer, KIND_ERROR, text.as_bytes()).await,
    }
}

pub async fn read_message<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<MediaMessage> {
    let kind = reader.read_u8().await?;
    let len = reader.read_u32().await? as usize;
    if len > MAX_PAYLOAD {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "screen payload too large",
        ));
    }
    let mut body = vec![0u8; len];
    if len > 0 {
        reader.read_exact(&mut body).await?;
    }
    match kind {
        KIND_CONFIG => {
            let wire: WireVideoConfig = serde_json::from_slice(&body)
                .map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
            Ok(MediaMessage::Config(VideoConfig::try_from(wire)?))
        }
        KIND_FRAME => {
            if body.len() < 17 {
                return Err(io::Error::new(ErrorKind::InvalidData, "truncated frame"));
            }
            let frame_id = u64::from_be_bytes(body[0..8].try_into().unwrap());
            let pts_micros = u64::from_be_bytes(body[8..16].try_into().unwrap());
            let keyframe = body[16] != 0;
            Ok(MediaMessage::Frame(EncodedVideoFrame {
                frame_id,
                pts_micros,
                keyframe,
                data: Bytes::copy_from_slice(&body[17..]),
            }))
        }
        KIND_GOODBYE => Ok(MediaMessage::Goodbye),
        KIND_ERROR => Ok(MediaMessage::Error(
            String::from_utf8_lossy(&body).into_owned(),
        )),
        _ => Err(io::Error::new(
            ErrorKind::InvalidData,
            "unknown screen kind",
        )),
    }
}

async fn write_raw<W: AsyncWrite + Unpin>(writer: &mut W, kind: u8, body: &[u8]) -> io::Result<()> {
    writer.write_u8(kind).await?;
    writer
        .write_u32(u32::try_from(body.len()).unwrap_or(0))
        .await?;
    writer.write_all(body).await?;
    writer.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    #[test]
    fn tcp_fallback_stays_on_private_networks() {
        for ok in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.20",
            "100.64.0.1",
            "100.127.255.255",
            "::1",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "::ffff:192.168.1.2",
        ] {
            assert!(tcp_fallback_allowed(ok.parse().unwrap()), "{ok}");
        }
        for public in [
            "8.8.8.8",
            "172.32.0.1",
            "100.128.0.1",
            "100.63.255.255",
            "203.0.113.4",
            "169.254.1.1",
            "2001:db8::1",
            "fec0::1",
            "::ffff:8.8.8.8",
        ] {
            assert!(!tcp_fallback_allowed(public.parse().unwrap()), "{public}");
        }
    }

    #[tokio::test]
    async fn handshake_and_frame_round_trip() {
        let (mut a, mut b) = duplex(64 * 1024);
        write_handshake(&mut a, "tok").await.unwrap();
        assert_eq!(read_handshake(&mut b).await.unwrap(), "tok");

        let config = VideoConfig {
            codec: VideoCodec::H264,
            width: 1280,
            height: 720,
            fps: 4,
            parameter_sets: vec![vec![0x67, 1], vec![0x68, 2]],
        };
        write_message(&mut a, &MediaMessage::Config(config.clone()))
            .await
            .unwrap();
        match read_message(&mut b).await.unwrap() {
            MediaMessage::Config(got) => assert_eq!(got, config),
            other => panic!("unexpected {other:?}"),
        }

        let frame = EncodedVideoFrame {
            frame_id: 7,
            pts_micros: 33_000,
            keyframe: true,
            data: Bytes::from_static(&[0, 0, 0, 1, 0x65, 9]),
        };
        write_message(&mut a, &MediaMessage::Frame(frame.clone()))
            .await
            .unwrap();
        match read_message(&mut b).await.unwrap() {
            MediaMessage::Frame(got) => {
                assert_eq!(got.frame_id, 7);
                assert!(got.keyframe);
                assert_eq!(got.data.as_ref(), frame.data.as_ref());
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
