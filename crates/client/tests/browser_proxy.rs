//! End-to-end loopback SOCKS5 proxy integration tests over an in-memory
//! `zeron_preview::mux::Mux` and `PeerScoped` host connector.

use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use zeron_client::browser_proxy::{
    BrowserCookie, MAX_COOKIE_RESPONSE_BYTES, StreamOpener, fetch_cookies_with_opener,
    start_with_opener,
};
use zeron_preview::mux::{BoxIo, Connector, Mux, PeerScoped, SocketTransport};

const SOCKS_VERSION: u8 = 0x05;
const AUTH_METHOD_USERPASS: u8 = 0x02;
const AUTH_METHOD_NONE_ACCEPTABLE: u8 = 0xFF;
const USERPASS_VERSION: u8 = 0x01;
const USERPASS_OK: u8 = 0x00;
const USERPASS_FAIL: u8 = 0x01;
const CMD_CONNECT: u8 = 0x01;
const ATYP_IPV4: u8 = 0x01;
const ATYP_DOMAIN: u8 = 0x03;
const ATYP_IPV6: u8 = 0x04;
const REP_SUCCEEDED: u8 = 0x00;
const REP_HOST_UNREACHABLE: u8 = 0x04;
const REP_COMMAND_NOT_SUPPORTED: u8 = 0x07;
const REP_ATYP_NOT_SUPPORTED: u8 = 0x08;

/// Host-side proxy connector for tests: records `(peer, service)` opens and
/// dials local TCP (mapping a synthetic domain to 127.0.0.1 to prove the
/// SOCKS5 client forwarded the domain verbatim without local DNS).
struct HostProxyConnector {
    seen: Arc<Mutex<Vec<(Option<String>, String)>>>,
    domain_override: String,
}

#[async_trait::async_trait]
impl Connector for HostProxyConnector {
    async fn connect(&self, service: &str) -> anyhow::Result<BoxIo> {
        self.connect_from(None, service).await
    }

    async fn connect_from(&self, peer: Option<&str>, service: &str) -> anyhow::Result<BoxIo> {
        self.seen
            .lock()
            .unwrap()
            .push((peer.map(str::to_owned), service.to_owned()));
        let rest = service
            .strip_prefix("proxy:")
            .ok_or_else(|| anyhow::anyhow!("bad prefix"))?;
        let (host, port_str) = if let Some(after) = rest.strip_prefix('[') {
            let (v6, p) = after
                .split_once("]:")
                .ok_or_else(|| anyhow::anyhow!("bad ipv6"))?;
            (v6, p)
        } else {
            rest.rsplit_once(':')
                .ok_or_else(|| anyhow::anyhow!("missing port"))?
        };
        let port: u16 = port_str.parse()?;
        let dial_host = if host == self.domain_override {
            "127.0.0.1"
        } else {
            host
        };
        let stream = TcpStream::connect((dial_host, port)).await?;
        Ok(Box::new(stream))
    }
}

struct MuxOpener {
    mux: Mux,
    warmed: Arc<Mutex<Vec<String>>>,
    opened_devices: Arc<Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl StreamOpener for MuxOpener {
    async fn open(&self, device: &str, service: &str) -> anyhow::Result<BoxIo> {
        self.opened_devices.lock().unwrap().push(device.to_owned());
        let stream = self.mux.open(service, false).await?;
        Ok(Box::new(stream))
    }

    fn warm(&self, device: &str) {
        self.warmed.lock().unwrap().push(device.to_owned());
    }
}

struct RefuseConnector;

#[async_trait::async_trait]
impl Connector for RefuseConnector {
    async fn connect(&self, _service: &str) -> anyhow::Result<BoxIo> {
        anyhow::bail!("viewer does not serve streams")
    }
}

async fn socks5_auth(stream: &mut TcpStream, user: &str, pass: &str) -> u8 {
    stream
        .write_all(&[SOCKS_VERSION, 2, 0x00, AUTH_METHOD_USERPASS])
        .await
        .unwrap();
    let mut method_resp = [0u8; 2];
    stream.read_exact(&mut method_resp).await.unwrap();
    assert_eq!(method_resp, [SOCKS_VERSION, AUTH_METHOD_USERPASS]);

    let mut auth = Vec::new();
    auth.push(USERPASS_VERSION);
    auth.push(user.len() as u8);
    auth.extend_from_slice(user.as_bytes());
    auth.push(pass.len() as u8);
    auth.extend_from_slice(pass.as_bytes());
    stream.write_all(&auth).await.unwrap();
    let mut auth_resp = [0u8; 2];
    stream.read_exact(&mut auth_resp).await.unwrap();
    assert_eq!(auth_resp[0], USERPASS_VERSION);
    auth_resp[1]
}

async fn spawn_echo_server(addr: &str) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind(addr).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 256];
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
    (port, task)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn socks5_loopback_end_to_end_over_mux() {
    let (echo_port, echo_task) = spawn_echo_server("127.0.0.1:0").await;

    let (a, b) = tokio::io::duplex(64 * 1024);
    let (ar, aw) = tokio::io::split(a);
    let (br, bw) = tokio::io::split(b);
    let stop = CancellationToken::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let host_connector = Arc::new(PeerScoped::new(
        "iphone-1",
        Arc::new(HostProxyConnector {
            seen: seen.clone(),
            domain_override: "remote-only.internal.test".into(),
        }),
    ));
    let _host_mux = Mux::start(
        Arc::new(SocketTransport::new(br, bw)),
        host_connector,
        false,
        stop.child_token(),
    );
    let client_mux = Mux::start(
        Arc::new(SocketTransport::new(ar, aw)),
        Arc::new(RefuseConnector),
        true,
        stop.child_token(),
    );

    let warmed = Arc::new(Mutex::new(Vec::new()));
    let opened_devices = Arc::new(Mutex::new(Vec::new()));
    let opener = Arc::new(MuxOpener {
        mux: client_mux,
        warmed: warmed.clone(),
        opened_devices: opened_devices.clone(),
    });

    let proxy = start_with_opener(
        opener,
        "mac-1".into(),
        None,
        stop.child_token(),
        &tokio::runtime::Handle::current(),
    )
    .await
    .unwrap();
    let info = proxy.info().clone();
    assert_eq!(info.username.len(), 32);
    assert_eq!(info.password.len(), 32);
    assert_eq!(*warmed.lock().unwrap(), vec!["mac-1".to_owned()]);

    // 1. No-auth only is rejected with 0xFF.
    {
        let mut s = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        s.write_all(&[SOCKS_VERSION, 1, 0x00]).await.unwrap();
        let mut resp = [0u8; 2];
        s.read_exact(&mut resp).await.unwrap();
        assert_eq!(resp, [SOCKS_VERSION, AUTH_METHOD_NONE_ACCEPTABLE]);
    }

    // 2. Wrong password is rejected with 0x01 0x01.
    {
        let mut s = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        assert_eq!(
            socks5_auth(&mut s, &info.username, "wrong-password").await,
            USERPASS_FAIL
        );
    }

    // 3. Domain name CONNECT: sent verbatim to host, round-trips HTTP bytes.
    {
        let mut s = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        assert_eq!(
            socks5_auth(&mut s, &info.username, &info.password).await,
            USERPASS_OK
        );
        let domain = b"remote-only.internal.test";
        let mut req = vec![SOCKS_VERSION, CMD_CONNECT, 0x00, ATYP_DOMAIN, domain.len() as u8];
        req.extend_from_slice(domain);
        req.extend_from_slice(&echo_port.to_be_bytes());
        s.write_all(&req).await.unwrap();

        let mut rep = [0u8; 10];
        s.read_exact(&mut rep).await.unwrap();
        assert_eq!(rep[0], SOCKS_VERSION);
        assert_eq!(rep[1], REP_SUCCEEDED);

        let payload = b"GET / HTTP/1.1\r\nHost: remote-only.internal.test\r\n\r\n";
        s.write_all(payload).await.unwrap();
        let mut echoed = vec![0u8; payload.len()];
        s.read_exact(&mut echoed).await.unwrap();
        assert_eq!(echoed, payload);
    }

    // 4. Hot-switch target device and CONNECT with IPv4.
    proxy.retarget("mac-2".into());
    {
        let mut s = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        assert_eq!(
            socks5_auth(&mut s, &info.username, &info.password).await,
            USERPASS_OK
        );
        let mut req = vec![SOCKS_VERSION, CMD_CONNECT, 0x00, ATYP_IPV4, 127, 0, 0, 1];
        req.extend_from_slice(&echo_port.to_be_bytes());
        s.write_all(&req).await.unwrap();

        let mut rep = [0u8; 10];
        s.read_exact(&mut rep).await.unwrap();
        assert_eq!(rep[1], REP_SUCCEEDED);

        s.write_all(b"hello-ipv4").await.unwrap();
        let mut echoed = [0u8; 10];
        s.read_exact(&mut echoed).await.unwrap();
        assert_eq!(&echoed, b"hello-ipv4");
    }

    // 5. IPv6 CONNECT formats target as proxy:[::1]:<port> (dial failure returns error reply).
    {
        let mut s = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        assert_eq!(
            socks5_auth(&mut s, &info.username, &info.password).await,
            USERPASS_OK
        );
        let mut req = vec![SOCKS_VERSION, CMD_CONNECT, 0x00, ATYP_IPV6];
        req.extend_from_slice(&std::net::Ipv6Addr::LOCALHOST.octets());
        req.extend_from_slice(&1u16.to_be_bytes());
        s.write_all(&req).await.unwrap();

        let mut rep = [0u8; 10];
        s.read_exact(&mut rep).await.unwrap();
        assert_eq!(rep[1], REP_HOST_UNREACHABLE);
    }

    // 6. Unsupported command (BIND = 0x02) -> 0x07.
    {
        let mut s = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        assert_eq!(
            socks5_auth(&mut s, &info.username, &info.password).await,
            USERPASS_OK
        );
        s.write_all(&[SOCKS_VERSION, 0x02, 0x00, ATYP_IPV4, 127, 0, 0, 1, 0, 80])
            .await
            .unwrap();
        let mut rep = [0u8; 10];
        s.read_exact(&mut rep).await.unwrap();
        assert_eq!(rep[1], REP_COMMAND_NOT_SUPPORTED);
    }

    // 7. Unsupported ATYP (0x09) -> 0x08.
    {
        let mut s = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
        assert_eq!(
            socks5_auth(&mut s, &info.username, &info.password).await,
            USERPASS_OK
        );
        s.write_all(&[SOCKS_VERSION, CMD_CONNECT, 0x00, 0x09])
            .await
            .unwrap();
        let mut rep = [0u8; 10];
        s.read_exact(&mut rep).await.unwrap();
        assert_eq!(rep[1], REP_ATYP_NOT_SUPPORTED);
    }

    let recorded = seen.lock().unwrap().clone();
    assert_eq!(
        recorded,
        vec![
            (
                Some("iphone-1".into()),
                format!("proxy:remote-only.internal.test:{echo_port}")
            ),
            (
                Some("iphone-1".into()),
                format!("proxy:127.0.0.1:{echo_port}")
            ),
            (Some("iphone-1".into()), "proxy:[::1]:1".into()),
        ]
    );
    assert_eq!(
        *opened_devices.lock().unwrap(),
        vec!["mac-1".to_owned(), "mac-2".to_owned(), "mac-2".to_owned()]
    );
    assert_eq!(
        *warmed.lock().unwrap(),
        vec!["mac-1".to_owned(), "mac-2".to_owned()]
    );

    drop(proxy);
    stop.cancel();
    echo_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn socks5_browser_proxy_falls_back_to_wss_relay_when_webrtc_unavailable() {
    use futures::{SinkExt, StreamExt};
    use std::collections::HashMap;
    use std::time::Duration;
    use tokio_tungstenite::tungstenite::{
        Message,
        handshake::server::{Request, Response},
    };
    use zeron_preview::peer::Peers;
    use zeron_preview::signaling;

    struct StaticToken;
    #[async_trait::async_trait]
    impl signaling::TokenSource for StaticToken {
        async fn token(&self) -> anyhow::Result<String> {
            Ok("relay-jwt".into())
        }
    }

    struct PeersOpener(Peers);
    #[async_trait::async_trait]
    impl StreamOpener for PeersOpener {
        async fn open(&self, device: &str, service: &str) -> anyhow::Result<BoxIo> {
            Ok(Box::new(self.0.open(device, service, false).await?))
        }
        fn warm(&self, _device: &str) {}
    }

    let (echo_port, echo_task) = spawn_echo_server("127.0.0.1:0").await;

    // Minimal local WS relay server mimicking PreviewRoom /preview/<org>/relay.
    let relay_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_addr = relay_listener.local_addr().unwrap();
    let relay_server = tokio::spawn(async move {
        type Ws = tokio_tungstenite::WebSocketStream<TcpStream>;
        let waiting: Arc<tokio::sync::Mutex<HashMap<String, Ws>>> =
            Arc::new(tokio::sync::Mutex::new(HashMap::new()));
        while let Ok((tcp, _)) = relay_listener.accept().await {
            let waiting = waiting.clone();
            tokio::spawn(async move {
                let session_cell = Arc::new(Mutex::new(String::new()));
                let cell = session_cell.clone();
                let Ok(ws) = tokio_tungstenite::accept_hdr_async(
                    tcp,
                    move |req: &Request, resp: Response| {
                        let url =
                            reqwest::Url::parse(&format!("http://edge{}", req.uri())).unwrap();
                        for (k, v) in url.query_pairs() {
                            if k == "session" {
                                *cell.lock().unwrap() = v.into_owned();
                            }
                        }
                        Ok(resp)
                    },
                )
                .await
                else {
                    return;
                };
                let session = session_cell.lock().unwrap().clone();
                let peer_ws = {
                    let mut map = waiting.lock().await;
                    if let Some(other) = map.remove(&session) {
                        Some(other)
                    } else {
                        map.insert(session, ws);
                        return;
                    }
                };
                let Some(other) = peer_ws else { return };
                let (mut w1, mut r1) = ws.split();
                let (mut w2, mut r2) = other.split();
                let _ = w1.send(Message::Text("ready".into())).await;
                let _ = w2.send(Message::Text("ready".into())).await;
                let a_to_b = async {
                    while let Some(Ok(msg)) = r1.next().await {
                        if let Message::Binary(data) = msg {
                            if w2.send(Message::Binary(data)).await.is_err() {
                                break;
                            }
                        }
                    }
                };
                let b_to_a = async {
                    while let Some(Ok(msg)) = r2.next().await {
                        if let Message::Binary(data) = msg {
                            if w1.send(Message::Binary(data)).await.is_err() {
                                break;
                            }
                        }
                    }
                };
                tokio::select! {
                    _ = a_to_b => {}
                    _ = b_to_a => {}
                }
            });
        }
    });

    let stop = CancellationToken::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let config = signaling::Config {
        edge_url: format!("http://{relay_addr}"),
        org_id: "org-1".into(),
        tokens: Arc::new(StaticToken),
    };
    let (mut host, mut host_out) = Peers::new(
        "dan-srv".into(),
        Arc::new(HostProxyConnector {
            seen: seen.clone(),
            domain_override: "internal.dan-srv.test".into(),
        }),
        stop.child_token(),
    );
    let (mut viewer, mut viewer_out) = Peers::new(
        "iphone-1".into(),
        Arc::new(RefuseConnector),
        stop.child_token(),
    );
    host.set_ice_servers(Vec::new()).unwrap();
    viewer.set_ice_servers(Vec::new()).unwrap();
    host.set_udp_addrs(vec!["127.0.0.1:0".into()]).unwrap();
    viewer.set_udp_addrs(vec!["127.0.0.1:0".into()]).unwrap();
    host.set_relay_config(config.clone()).unwrap();
    viewer.set_relay_config(config).unwrap();
    viewer
        .set_direct_timeout(Duration::from_millis(300))
        .unwrap();

    // Drop WebRTC SDP/connect signaling to force fallback; only deliver `relay`.
    let host_sig = host.clone();
    let forward_v = tokio::spawn(async move {
        while let Some(msg) = viewer_out.recv().await {
            if msg.signal.kind == "relay" {
                let h = host_sig.clone();
                tokio::spawn(async move {
                    let _ = h.signal("iphone-1", msg.signal).await;
                });
            }
        }
    });
    let forward_h = tokio::spawn(async move {
        while host_out.recv().await.is_some() {}
    });

    let proxy = start_with_opener(
        Arc::new(PeersOpener(viewer.clone())),
        "dan-srv".into(),
        None,
        stop.child_token(),
        &tokio::runtime::Handle::current(),
    )
    .await
    .unwrap();
    let info = proxy.info().clone();

    let mut s = TcpStream::connect(("127.0.0.1", info.port)).await.unwrap();
    assert_eq!(
        socks5_auth(&mut s, &info.username, &info.password).await,
        USERPASS_OK
    );
    let domain = b"internal.dan-srv.test";
    let mut req = vec![SOCKS_VERSION, CMD_CONNECT, 0x00, ATYP_DOMAIN, domain.len() as u8];
    req.extend_from_slice(domain);
    req.extend_from_slice(&echo_port.to_be_bytes());
    s.write_all(&req).await.unwrap();

    let mut rep = [0u8; 10];
    s.read_exact(&mut rep).await.unwrap();
    assert_eq!(rep[1], REP_SUCCEEDED);

    let payload = b"GET /health HTTP/1.1\r\nHost: internal.dan-srv.test\r\n\r\n";
    s.write_all(payload).await.unwrap();
    let mut echoed = vec![0u8; payload.len()];
    s.read_exact(&mut echoed).await.unwrap();
    assert_eq!(echoed, payload);

    assert!(viewer.is_relayed("dan-srv").await);
    assert!(host.is_relayed("iphone-1").await);
    assert_eq!(
        *seen.lock().unwrap(),
        vec![(
            Some("iphone-1".into()),
            format!("proxy:internal.dan-srv.test:{echo_port}")
        )]
    );

    drop(proxy);
    stop.cancel();
    host.clear().await;
    viewer.clear().await;
    forward_v.abort();
    forward_h.abort();
    relay_server.abort();
    echo_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proxy_cookies_roundtrip_over_mux() {
    use std::io;
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
    use zeron_client::ClientError;

    struct VecStream {
        data: Vec<u8>,
        pos: usize,
    }
    impl AsyncRead for VecStream {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if self.pos < self.data.len() {
                let n = (self.data.len() - self.pos).min(buf.remaining());
                buf.put_slice(&self.data[self.pos..self.pos + n]);
                self.pos += n;
            }
            Poll::Ready(Ok(()))
        }
    }
    impl AsyncWrite for VecStream {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Ready(Ok(buf.len()))
        }
        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    struct HostCookiesConnector {
        seen: Arc<Mutex<Vec<(Option<String>, String)>>>,
        cookies: Vec<BrowserCookie>,
    }

    #[async_trait::async_trait]
    impl Connector for HostCookiesConnector {
        async fn connect(&self, service: &str) -> anyhow::Result<BoxIo> {
            self.connect_from(None, service).await
        }

        async fn connect_from(&self, peer: Option<&str>, service: &str) -> anyhow::Result<BoxIo> {
            let peer = peer
                .filter(|p| !p.is_empty())
                .ok_or_else(|| anyhow::anyhow!("unauthenticated"))?;
            self.seen
                .lock()
                .unwrap()
                .push((Some(peer.to_owned()), service.to_owned()));
            let host = service
                .strip_prefix("proxy-cookies:")
                .ok_or_else(|| anyhow::anyhow!("bad prefix"))?;
            if host == "oversize.test" {
                return Ok(Box::new(VecStream {
                    data: vec![b'x'; MAX_COOKIE_RESPONSE_BYTES + 128],
                    pos: 0,
                }));
            }
            let payload = serde_json::to_vec(&self.cookies)?;
            Ok(Box::new(VecStream {
                data: payload,
                pos: 0,
            }))
        }
    }

    let expected = vec![
        BrowserCookie {
            name: "session_id".into(),
            value: "secret-cookie-value".into(),
            domain: ".github.com".into(),
            path: "/".into(),
            expires_unix: Some(1_900_000_000.0),
            secure: true,
            http_only: true,
        },
        BrowserCookie {
            name: "prefs".into(),
            value: "dark".into(),
            domain: "api.github.com".into(),
            path: "/v3".into(),
            expires_unix: None,
            secure: false,
            http_only: false,
        },
    ];

    let (a, b) = tokio::io::duplex(64 * 1024);
    let (ar, aw) = tokio::io::split(a);
    let (br, bw) = tokio::io::split(b);
    let stop = CancellationToken::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let host_connector = Arc::new(PeerScoped::new(
        "iphone-1",
        Arc::new(HostCookiesConnector {
            seen: seen.clone(),
            cookies: expected.clone(),
        }),
    ));
    let _host_mux = Mux::start(
        Arc::new(SocketTransport::new(br, bw)),
        host_connector,
        false,
        stop.child_token(),
    );
    let client_mux = Mux::start(
        Arc::new(SocketTransport::new(ar, aw)),
        Arc::new(RefuseConnector),
        true,
        stop.child_token(),
    );

    let opener = MuxOpener {
        mux: client_mux,
        warmed: Arc::new(Mutex::new(Vec::new())),
        opened_devices: Arc::new(Mutex::new(Vec::new())),
    };

    // 1. Valid host round-trips JSON cookies over Mux.
    let fetched = fetch_cookies_with_opener(&opener, "mac-1", "api.github.com")
        .await
        .unwrap();
    assert_eq!(fetched, expected);

    // 2. Invalid hosts and empty device_id are rejected locally without opening a stream.
    for (dev, host) in [
        ("", "github.com"),
        ("mac-1", ""),
        ("mac-1", "*"),
        ("mac-1", "github.com:443"),
        ("mac-1", "github.com/path"),
        ("mac-1", "bad host"),
    ] {
        let err = fetch_cookies_with_opener(&opener, dev, host)
            .await
            .unwrap_err();
        assert!(
            matches!(err, ClientError::InvalidArgument(_)),
            "expected InvalidArgument for ({dev:?}, {host:?}), got {err:?}"
        );
    }

    // 3. Responses over 2 MiB are rejected with HostError.
    let err = fetch_cookies_with_opener(&opener, "mac-1", "oversize.test")
        .await
        .unwrap_err();
    assert!(
        matches!(err, ClientError::HostError(_)),
        "expected HostError for oversize response, got {err:?}"
    );

    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            (
                Some("iphone-1".into()),
                "proxy-cookies:api.github.com".into()
            ),
            (
                Some("iphone-1".into()),
                "proxy-cookies:oversize.test".into()
            ),
        ]
    );

    stop.cancel();
}
