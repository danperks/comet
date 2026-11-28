//! QUIC transport for screen share. Video, input, and feedback ride
//! unreliable datagrams ([`zeron_screen_wire::Datagram`]); control messages
//! ride one reliable bi-directional stream, length-prefixed. TLS 1.3 is
//! always on: the host mints a self-signed certificate per engine run and
//! pins its SHA-256 in the SDP, so viewers authenticate the exact host they
//! were offered without any CA.

use std::io::{self, ErrorKind};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use zeron_capture::{VideoCodec, VideoConfig};
use zeron_screen_wire::{ControlMessage, WireCodec, WireConfig};

/// ALPN for the screen transport; doubles as the TLS server name the
/// self-signed certificate carries. Wire contract with the iOS viewer.
pub const ALPN: &[u8] = b"comet-screen";
const SERVER_NAME: &str = "comet-screen";
const MAX_CONTROL_LEN: usize = 1024 * 1024;
const IDLE_TIMEOUT: Duration = Duration::from_secs(20);
const KEEP_ALIVE: Duration = Duration::from_secs(5);

/// A listening QUIC endpoint plus what the SDP needs to advertise it.
pub struct HostQuic {
    pub endpoint: quinn::Endpoint,
    pub port: u16,
    pub cert_sha256_hex: String,
    /// The endpoint's own socket as a public STUN server saw it, when one
    /// answered in time ([`super::stun::SOCKET_PROBE_BUDGET`]).
    pub srflx: Option<SocketAddrV4>,
}

/// Start the host endpoint, preferring the TCP listener's port number so the
/// SDP stays symmetric; any port works since the offer carries it. The
/// endpoint's socket asks the public STUN server for its mapping first.
pub async fn start_host(preferred_port: u16) -> Result<HostQuic, String> {
    start_host_probing(preferred_port, Some(zeron_proto::screen::STUN_SERVER)).await
}

/// [`start_host`] asking `stun` (or nobody) for the socket's mapping.
pub async fn start_host_probing(
    preferred_port: u16,
    stun: Option<&str>,
) -> Result<HostQuic, String> {
    let issued = rcgen::generate_simple_self_signed(vec![SERVER_NAME.to_string()])
        .map_err(|e| format!("mint screen certificate: {e}"))?;
    let cert_der = CertificateDer::from(issued.cert);
    let key_der = PrivateKeyDer::try_from(issued.signing_key.serialize_der())
        .map_err(|e| format!("encode screen key: {e}"))?;
    let cert_sha256_hex = hex(&Sha256::digest(cert_der.as_ref()));

    let mut tls = rustls::ServerConfig::builder_with_provider(ring_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("screen tls config: {e}"))?
        .with_no_client_auth()
        .with_single_cert(vec![cert_der], key_der)
        .map_err(|e| format!("screen tls certificate: {e}"))?;
    tls.alpn_protocols = vec![ALPN.to_vec()];

    let quic_tls =
        QuicServerConfig::try_from(tls).map_err(|e| format!("screen quic config: {e}"))?;
    let mut server = quinn::ServerConfig::with_crypto(Arc::new(quic_tls));
    server.transport_config(transport_config());

    // The socket is bound before the endpoint exists so STUN asks about the
    // very port viewers will dial: a NAT maps each socket on its own.
    let socket = bind_socket(preferred_port)?;
    let srflx = match stun {
        Some(stun) => {
            super::stun::mapped_address_of(&socket, stun, super::stun::SOCKET_PROBE_BUDGET).await
        }
        None => None,
    };
    let port = socket
        .local_addr()
        .map_err(|e| format!("screen quic addr: {e}"))?
        .port();
    let endpoint = quinn::Endpoint::new(
        quinn::EndpointConfig::default(),
        Some(server),
        socket,
        Arc::new(quinn::TokioRuntime),
    )
    .map_err(|e| format!("screen quic endpoint: {e}"))?;
    Ok(HostQuic {
        endpoint,
        port,
        cert_sha256_hex,
        srflx,
    })
}

fn bind_socket(preferred_port: u16) -> Result<std::net::UdpSocket, String> {
    let preferred = SocketAddr::from((Ipv4Addr::UNSPECIFIED, preferred_port));
    std::net::UdpSocket::bind(preferred)
        .or_else(|_| std::net::UdpSocket::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))))
        .map_err(|e| format!("screen quic bind: {e}"))
}

/// Dial `addr` and require the certificate whose SHA-256 the SDP pinned.
/// Returns the endpoint too: it owns the UDP socket and must outlive the
/// connection.
pub async fn connect(
    addr: SocketAddr,
    cert_sha256_hex: &str,
) -> Result<(quinn::Endpoint, quinn::Connection), String> {
    let expected = parse_hex32(cert_sha256_hex).ok_or("bad pinned certificate hash")?;
    let provider = ring_provider();
    let mut tls = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("screen tls config: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedCertVerifier { expected, provider }))
        .with_no_client_auth();
    tls.alpn_protocols = vec![ALPN.to_vec()];

    let quic_tls =
        QuicClientConfig::try_from(tls).map_err(|e| format!("screen quic config: {e}"))?;
    let mut config = quinn::ClientConfig::new(Arc::new(quic_tls));
    config.transport_config(transport_config());

    let bind = match addr {
        SocketAddr::V4(_) => SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
        SocketAddr::V6(_) => SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, 0)),
    };
    let mut endpoint =
        quinn::Endpoint::client(bind).map_err(|e| format!("screen quic client bind: {e}"))?;
    endpoint.set_default_client_config(config);
    let connection = endpoint
        .connect(addr, SERVER_NAME)
        .map_err(|e| format!("screen quic connect: {e}"))?
        .await
        .map_err(|e| format!("screen quic connect: {e}"))?;
    Ok((endpoint, connection))
}

const DATAGRAM_SEND_BUFFER: usize = 64 * 1024;

fn transport_config() -> Arc<quinn::TransportConfig> {
    let mut transport = quinn::TransportConfig::default();
    transport.max_idle_timeout(Some(IDLE_TIMEOUT.try_into().expect("valid idle timeout")));
    transport.keep_alive_interval(Some(KEEP_ALIVE));
    // Everything queued here is latency (64 KB is ~430 ms at 1.2 Mbps); the
    // host's video send task waits for room rather than overfilling it.
    transport.datagram_send_buffer_size(DATAGRAM_SEND_BUFFER);
    Arc::new(transport)
}

fn ring_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Accepts exactly the offered certificate, by digest. Handshake signatures
/// are still verified, so pinning proves possession of the private key —
/// replaying the public certificate alone cannot pass.
#[derive(Debug)]
struct PinnedCertVerifier {
    expected: [u8; 32],
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if Sha256::digest(end_entity.as_ref()).as_slice() == self.expected {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::PeerIncompatible(
            rustls::PeerIncompatible::Tls12NotOffered,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Length-prefixed [`ControlMessage`] framing for the reliable stream.
pub async fn write_control<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &ControlMessage,
) -> io::Result<()> {
    let body = message.encode();
    writer
        .write_u32(u32::try_from(body.len()).map_err(|_| ErrorKind::InvalidData)?)
        .await?;
    writer.write_all(&body).await?;
    writer.flush().await
}

pub async fn read_control<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<ControlMessage> {
    let len = reader.read_u32().await? as usize;
    if len > MAX_CONTROL_LEN {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "control message too large",
        ));
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await?;
    ControlMessage::decode(&body).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))
}

pub fn wire_config(config: &VideoConfig) -> WireConfig {
    WireConfig {
        codec: match config.codec {
            VideoCodec::H264 => WireCodec::H264,
            VideoCodec::Hevc => WireCodec::Hevc,
        },
        width: config.width,
        height: config.height,
        fps: config.fps,
        parameter_sets: config.parameter_sets.clone(),
    }
}

pub fn video_config(wire: &WireConfig) -> VideoConfig {
    VideoConfig {
        codec: match wire.codec {
            WireCodec::H264 => VideoCodec::H264,
            WireCodec::Hevc => VideoCodec::Hevc,
        },
        width: wire.width,
        height: wire.height,
        fps: wire.fps,
        parameter_sets: wire.parameter_sets.clone(),
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn parse_hex32(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, chunk) in hex.as_bytes().chunks(2).enumerate() {
        let s = std::str::from_utf8(chunk).ok()?;
        out[i] = u8::from_str_radix(s, 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips() {
        let digest: Vec<u8> = (0..32).collect();
        let encoded = hex(&digest);
        assert_eq!(parse_hex32(&encoded).unwrap().to_vec(), digest);
        assert_eq!(parse_hex32("zz"), None);
        assert_eq!(parse_hex32(&"g".repeat(64)), None);
    }

    #[test]
    fn config_conversion_round_trips() {
        let config = VideoConfig {
            codec: VideoCodec::Hevc,
            width: 3456,
            height: 2234,
            fps: 60,
            parameter_sets: vec![vec![1], vec![2], vec![3]],
        };
        assert_eq!(video_config(&wire_config(&config)), config);
    }

    #[tokio::test]
    async fn control_framing_round_trips() {
        let (mut a, mut b) = tokio::io::duplex(4096);
        write_control(&mut a, &ControlMessage::KeyframeRequest)
            .await
            .unwrap();
        assert_eq!(
            read_control(&mut b).await.unwrap(),
            ControlMessage::KeyframeRequest
        );
    }

    /// Full loopback: pinned TLS handshake, control stream, and datagrams.
    #[tokio::test]
    async fn host_and_viewer_speak_quic() {
        let host = start_host_probing(0, None).await.expect("host endpoint");
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, host.port));
        let accept = tokio::spawn({
            let endpoint = host.endpoint.clone();
            async move {
                let incoming = endpoint.accept().await.expect("incoming");
                let connection = incoming.await.expect("accept");
                let (mut send, mut recv) = connection.accept_bi().await.expect("bi");
                let got = read_control(&mut recv).await.expect("control");
                assert_eq!(got, ControlMessage::KeyframeRequest);
                write_control(&mut send, &ControlMessage::Goodbye)
                    .await
                    .expect("write");
                connection
                    .send_datagram(bytes::Bytes::from_static(&[9, 9, 9]))
                    .expect("datagram");
                // Hold the connection until the client has read everything.
                let _ = recv.read_to_end(16).await;
            }
        });

        let (_endpoint, connection) = connect(addr, &host.cert_sha256_hex)
            .await
            .expect("pinned connect");
        let (mut send, mut recv) = connection.open_bi().await.expect("open bi");
        write_control(&mut send, &ControlMessage::KeyframeRequest)
            .await
            .expect("write");
        assert_eq!(
            read_control(&mut recv).await.expect("read"),
            ControlMessage::Goodbye
        );
        assert_eq!(
            connection.read_datagram().await.expect("datagram").as_ref(),
            &[9, 9, 9]
        );
        send.finish().expect("finish");
        accept.await.expect("host task");
    }

    /// Datagram round trip on one machine. Ignored in CI; run with
    /// `--ignored --nocapture` for the screen-share speed report.
    #[tokio::test]
    #[ignore = "timing probe, not a correctness gate"]
    async fn loopback_and_lan_datagram_rtt() {
        let host = start_host_probing(0, None).await.expect("host endpoint");
        let payload = vec![0u8; 256];
        let loopback = SocketAddr::from((Ipv4Addr::LOCALHOST, host.port));
        let loop_us = ping_rtt(&host, loopback, &payload, 40)
            .await
            .expect("loopback");
        eprintln!(
            "path=loopback ice=host/127.0.0.1 samples={} p50_us={} p95_us={}",
            loop_us.len(),
            pct(&loop_us, 50),
            pct(&loop_us, 95)
        );

        let lan = std::net::UdpSocket::bind("0.0.0.0:0").ok().and_then(|s| {
            s.connect("8.8.8.8:80").ok()?;
            match s.local_addr().ok()?.ip() {
                std::net::IpAddr::V4(ip) if !ip.is_loopback() => {
                    Some(SocketAddr::from((ip, host.port)))
                }
                _ => None,
            }
        });
        if let Some(addr) = lan {
            match tokio::time::timeout(Duration::from_secs(3), ping_rtt(&host, addr, &payload, 40))
                .await
            {
                Ok(Ok(lan_us)) => eprintln!(
                    "path=lan ice=host/{} samples={} p50_us={} p95_us={}",
                    addr.ip(),
                    lan_us.len(),
                    pct(&lan_us, 50),
                    pct(&lan_us, 95)
                ),
                Ok(Err(err)) => eprintln!("path=lan ice=host/{} failed: {err}", addr.ip()),
                Err(_) => eprintln!(
                    "path=lan ice=host/{} skipped (hairpin timed out; same-host LAN dial)",
                    addr.ip()
                ),
            }
        } else {
            eprintln!("path=lan skipped (no non-loopback ipv4)");
        }

        let stun_start = std::time::Instant::now();
        let srflx = crate::screen::stun::reflexive_ipv4().await;
        eprintln!(
            "path=stun ice=srflx addr={srflx:?} rtt_ms={} note=binding-only-not-media",
            stun_start.elapsed().as_millis()
        );
    }

    async fn ping_rtt(
        host: &HostQuic,
        addr: SocketAddr,
        payload: &[u8],
        n: usize,
    ) -> Result<Vec<u64>, String> {
        let endpoint = host.endpoint.clone();
        tokio::spawn(async move {
            let incoming = endpoint.accept().await.expect("incoming");
            let connection = incoming.await.expect("accept");
            let (mut send, mut recv) = connection.accept_bi().await.expect("bi");
            let _ = read_control(&mut recv).await.expect("ready");
            write_control(&mut send, &ControlMessage::Goodbye)
                .await
                .expect("ack");
            for _ in 0..n {
                let bytes = connection.read_datagram().await.expect("read");
                connection.send_datagram(bytes).expect("echo");
            }
            let _ = recv.read_to_end(16).await;
        });
        let (_ep, connection) = connect(addr, &host.cert_sha256_hex).await?;
        let (mut send, mut recv) = connection.open_bi().await.expect("open bi");
        write_control(&mut send, &ControlMessage::KeyframeRequest)
            .await
            .expect("ready");
        let _ = read_control(&mut recv).await.expect("ack");
        let mut samples = Vec::with_capacity(n);
        for i in 0..n {
            let mut body = payload.to_vec();
            body[0] = i as u8;
            let t0 = std::time::Instant::now();
            connection
                .send_datagram(bytes::Bytes::from(body))
                .expect("send");
            let _ = connection.read_datagram().await.expect("echo");
            samples.push(t0.elapsed().as_micros() as u64);
        }
        send.finish().ok();
        samples.sort_unstable();
        Ok(samples)
    }

    fn pct(sorted: &[u64], p: usize) -> u64 {
        if sorted.is_empty() {
            return 0;
        }
        let i = ((sorted.len() - 1) * p) / 100;
        sorted[i]
    }

    /// STUN runs on the endpoint's own socket, so the mapping it reports is
    /// the QUIC port itself, and the endpoint still serves on it afterwards.
    #[tokio::test]
    async fn host_learns_its_own_sockets_mapping() {
        let stun = crate::screen::stun::tests::loopback_stun_server().await;
        let host = start_host_probing(0, Some(&stun.to_string()))
            .await
            .expect("host endpoint");
        let srflx = host.srflx.expect("loopback stun answers");
        assert_eq!(srflx.port(), host.port);
        assert_eq!(*srflx.ip(), Ipv4Addr::LOCALHOST);

        tokio::spawn({
            let endpoint = host.endpoint.clone();
            async move {
                let connection = endpoint.accept().await.unwrap().await.unwrap();
                let (mut send, mut recv) = connection.accept_bi().await.unwrap();
                let _ = read_control(&mut recv).await;
                write_control(&mut send, &ControlMessage::Goodbye)
                    .await
                    .unwrap();
                let _ = recv.read_to_end(16).await;
            }
        });
        let (_endpoint, connection) = connect(SocketAddr::V4(srflx), &host.cert_sha256_hex)
            .await
            .expect("dial the mapping");
        let (mut send, mut recv) = connection.open_bi().await.unwrap();
        write_control(&mut send, &ControlMessage::KeyframeRequest)
            .await
            .unwrap();
        assert_eq!(
            read_control(&mut recv).await.unwrap(),
            ControlMessage::Goodbye
        );
    }

    /// A viewer pinning a different hash must fail the handshake.
    #[tokio::test]
    async fn wrong_pin_is_rejected() {
        let host = start_host_probing(0, None).await.expect("host endpoint");
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, host.port));
        tokio::spawn({
            let endpoint = host.endpoint.clone();
            async move {
                while let Some(incoming) = endpoint.accept().await {
                    let _ = incoming.await;
                }
            }
        });
        let wrong = "00".repeat(32);
        let err = connect(addr, &wrong).await.expect_err("must fail");
        assert!(err.contains("connect"), "unexpected error: {err}");
    }
}
