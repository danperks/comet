//! Host-side `"proxy:"` TCP dialer over [`zeron_preview::PreviewService`].
//!
//! Paired viewer devices open multiplexed streams named `"proxy:<host>:<port>"`
//! (with bracketed IPv6, e.g. `"proxy:[::1]:3000"`) to tunnel browser traffic
//! through this host's network (localhost dev servers, LAN/Tailscale hosts,
//! corporate VPNs, and remote DNS resolution).

use std::collections::HashMap;
use std::io;
use std::net::Ipv6Addr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use zeron_preview::mux::{BoxIo, Connector};

/// Stream service id prefix registered on [`zeron_preview::PreviewService`].
pub const SERVICE_PREFIX: &str = "proxy:";

/// Maximum concurrent proxied TCP streams allowed per authenticated peer.
pub const MAX_STREAMS_PER_PEER: usize = 64;

/// Timeout applied to outbound TCP connects on the host.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// Parsed `"proxy:<host>:<port>"` target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyTarget {
    /// Hostname, IPv4 literal, or unbracketed IPv6 literal (ready for
    /// `TcpStream::connect((host, port))`).
    pub host: String,
    pub port: u16,
}

/// Parse `"proxy:<host>:<port>"` into a validated [`ProxyTarget`].
///
/// Accepts hostnames (`localhost`, `foo.ts.net`), IPv4 (`127.0.0.1`), and
/// bracketed IPv6 (`[::1]`). Rejects empty hosts, whitespace/control chars,
/// unbracketed IPv6, or port 0.
pub fn parse_target(service: &str) -> anyhow::Result<ProxyTarget> {
    let rest = service
        .strip_prefix(SERVICE_PREFIX)
        .ok_or_else(|| anyhow::anyhow!("invalid proxy service id"))?;
    anyhow::ensure!(
        !rest.is_empty() && !rest.chars().any(|c| c.is_whitespace() || c.is_control()),
        "invalid proxy target"
    );

    let (host, port_str) = if let Some(after_open) = rest.strip_prefix('[') {
        let (ipv6, after_close) = after_open
            .split_once("]:")
            .ok_or_else(|| anyhow::anyhow!("invalid bracketed IPv6 proxy target"))?;
        let parsed: Ipv6Addr = ipv6
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid IPv6 address in proxy target"))?;
        (parsed.to_string(), after_close)
    } else {
        let (host, port_str) = rest
            .rsplit_once(':')
            .ok_or_else(|| anyhow::anyhow!("missing port in proxy target"))?;
        anyhow::ensure!(
            !host.is_empty() && !host.contains([':', '[', ']']),
            "invalid host in proxy target"
        );
        (host.to_owned(), port_str)
    };

    anyhow::ensure!(
        !port_str.is_empty() && port_str.bytes().all(|b| b.is_ascii_digit()),
        "invalid port in proxy target"
    );
    let port: u16 = port_str
        .parse()
        .map_err(|_| anyhow::anyhow!("port out of range in proxy target"))?;
    anyhow::ensure!(port != 0, "proxy target port must be non-zero");

    Ok(ProxyTarget { host, port })
}

/// Host-side `"proxy:"` stream service.
pub struct Service {
    max_streams_per_peer: usize,
    connect_timeout: Duration,
    peers: Mutex<HashMap<String, Arc<Semaphore>>>,
}

impl Default for Service {
    fn default() -> Self {
        Self::new()
    }
}

impl Service {
    pub fn new() -> Self {
        Self::with_limits(MAX_STREAMS_PER_PEER, CONNECT_TIMEOUT)
    }

    pub fn with_limits(max_streams_per_peer: usize, connect_timeout: Duration) -> Self {
        Self {
            max_streams_per_peer,
            connect_timeout,
            peers: Mutex::new(HashMap::new()),
        }
    }

    fn acquire_peer_slot(&self, peer: &str) -> anyhow::Result<OwnedSemaphorePermit> {
        let sem = {
            let mut peers = self
                .peers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            peers.retain(|key, sem| {
                key == peer
                    || Arc::strong_count(sem) > 1
                    || sem.available_permits() < self.max_streams_per_peer
            });
            peers
                .entry(peer.to_owned())
                .or_insert_with(|| Arc::new(Semaphore::new(self.max_streams_per_peer)))
                .clone()
        };
        sem.try_acquire_owned()
            .map_err(|_| anyhow::anyhow!("too many active proxy streams for peer"))
    }
}

/// `TcpStream` wrapper that holds a peer's concurrency semaphore permit for the
/// lifetime of the stream.
struct GuardedStream {
    stream: TcpStream,
    _permit: OwnedSemaphorePermit,
}

impl AsyncRead for GuardedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for GuardedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

#[async_trait::async_trait]
impl Connector for Service {
    async fn connect(&self, service: &str) -> anyhow::Result<BoxIo> {
        self.connect_from(None, service).await
    }

    async fn connect_from(&self, peer: Option<&str>, service: &str) -> anyhow::Result<BoxIo> {
        let peer = peer
            .filter(|p| !p.is_empty())
            .ok_or_else(|| anyhow::anyhow!("proxy streams require an authenticated peer"))?;
        let target = parse_target(service)?;
        let permit = self.acquire_peer_slot(peer)?;

        let stream = tokio::time::timeout(
            self.connect_timeout,
            TcpStream::connect((target.host.as_str(), target.port)),
        )
        .await
        .map_err(|_| {
            anyhow::anyhow!("proxy connect to {}:{} timed out", target.host, target.port)
        })?
        .map_err(|err| {
            anyhow::anyhow!("proxy connect to {}:{} failed: {err}", target.host, target.port)
        })?;
        let _ = stream.set_nodelay(true);

        Ok(Box::new(GuardedStream {
            stream,
            _permit: permit,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn parses_valid_targets() {
        assert_eq!(
            parse_target("proxy:localhost:3000").unwrap(),
            ProxyTarget {
                host: "localhost".into(),
                port: 3000,
            }
        );
        assert_eq!(
            parse_target("proxy:foo.ts.net:443").unwrap(),
            ProxyTarget {
                host: "foo.ts.net".into(),
                port: 443,
            }
        );
        assert_eq!(
            parse_target("proxy:127.0.0.1:8080").unwrap(),
            ProxyTarget {
                host: "127.0.0.1".into(),
                port: 8080,
            }
        );
        assert_eq!(
            parse_target("proxy:100.64.0.5:8443").unwrap(),
            ProxyTarget {
                host: "100.64.0.5".into(),
                port: 8443,
            }
        );
        assert_eq!(
            parse_target("proxy:[::1]:3000").unwrap(),
            ProxyTarget {
                host: "::1".into(),
                port: 3000,
            }
        );
        assert_eq!(
            parse_target("proxy:[2001:db8::1]:65535").unwrap(),
            ProxyTarget {
                host: "2001:db8::1".into(),
                port: 65535,
            }
        );
    }

    #[test]
    fn rejects_invalid_targets() {
        for bad in [
            "",
            "other:localhost:3000",
            "proxy:",
            "proxy::3000",
            "proxy:localhost:",
            "proxy:localhost:0",
            "proxy:localhost:65536",
            "proxy:localhost:+80",
            "proxy:localhost:-1",
            "proxy:localhost:abc",
            "proxy:local host:3000",
            "proxy:localhost:3000\n",
            "proxy:localhost\r:3000",
            "proxy:localhost\0:3000",
            "proxy:::1:3000",
            "proxy:[::1:3000",
            "proxy:[not-ipv6]:3000",
            "proxy:[::1]:0",
            "proxy:[] :3000",
            "proxy:localhost",
        ] {
            assert!(parse_target(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[tokio::test]
    async fn rejects_unauthenticated_peers() {
        let service = Service::new();
        let err = service
            .connect_from(None, "proxy:127.0.0.1:80")
            .await
            .err()
            .expect("peer=None must be rejected");
        assert!(err.to_string().contains("authenticated peer"), "{err}");

        let err = service
            .connect_from(Some(""), "proxy:127.0.0.1:80")
            .await
            .err()
            .expect("empty peer must be rejected");
        assert!(err.to_string().contains("authenticated peer"), "{err}");

        let err = service
            .connect("proxy:127.0.0.1:80")
            .await
            .err()
            .expect("direct connect without peer must be rejected");
        assert!(err.to_string().contains("authenticated peer"), "{err}");
    }

    #[tokio::test]
    async fn dials_tcp_and_enforces_per_peer_concurrency_limit() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let echo_task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 64];
                    while let Ok(n) = socket.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        if socket.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });

        let service = Service::with_limits(2, Duration::from_secs(5));
        let target = format!("proxy:127.0.0.1:{}", addr.port());

        let mut s1 = service.connect_from(Some("peer-a"), &target).await.unwrap();
        let s2 = service.connect_from(Some("peer-a"), &target).await.unwrap();

        // Third concurrent stream for peer-a hits the cap.
        let err = service
            .connect_from(Some("peer-a"), &target)
            .await
            .err()
            .expect("should hit per-peer limit");
        assert!(err.to_string().contains("too many active proxy streams"), "{err}");

        // Another peer has its own independent quota.
        let s_other = service.connect_from(Some("peer-b"), &target).await.unwrap();

        // Verify data round-trips on s1.
        s1.write_all(b"ping").await.unwrap();
        let mut reply = [0u8; 4];
        s1.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"ping");

        // Dropping s2 frees a slot for peer-a.
        drop(s2);
        let s3 = service.connect_from(Some("peer-a"), &target).await.unwrap();
        drop((s1, s3, s_other));
        echo_task.abort();
    }
}
