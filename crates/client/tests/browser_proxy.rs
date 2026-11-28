//! End-to-end loopback SOCKS5 proxy integration tests over an in-memory
//! `zeron_preview::mux::Mux` and `PeerScoped` host connector.

use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use zeron_client::browser_proxy::{StreamOpener, start_with_opener};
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
