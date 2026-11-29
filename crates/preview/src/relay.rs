//! Authenticated edge WSS binary relay transport, used as a transparent
//! fallback when direct WebRTC P2P cannot connect (blocked UDP, symmetric NAT).
//!
//! Both viewer and host authenticate via the existing `/preview/<org>/relay`
//! edge auth path, wait for the room's `"ready"` pairing signal, and then run
//! the exact same [`crate::mux::Mux`] framing over binary WebSocket frames.

use crate::{mux::Transport, signaling};
use anyhow::Context;
use futures::{
    SinkExt, StreamExt,
    stream::{SplitSink, SplitStream},
};
use std::{sync::Arc, time::Duration};
use tokio::sync::Mutex;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{Message, client::IntoClientRequest, protocol::WebSocketConfig},
};
use tokio_util::sync::CancellationToken;

/// Maximum binary WebSocket message size accepted on the relay socket (matches edge).
const MAX_RELAY_MESSAGE: usize = 256 * 1024;
/// Maximum Mux frame size (`CHUNK + 5`, matching `ChannelTransport`).
const MAX_MUX_FRAME: usize = 8197;
/// Maximum time to establish the TLS/WS handshake to the edge relay.
const DIAL_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum time to wait for the peer to join the relay session after connecting.
const PAIR_TIMEOUT: Duration = Duration::from_secs(15);
/// Keepalive ping interval so the edge 60s idle alarm does not drop quiet sessions.
const PING_INTERVAL: Duration = Duration::from_secs(20);

type WsStream = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

/// Dials an authenticated relay transport for a coordinated `(session, role, device)`.
#[async_trait::async_trait]
pub trait RelayDialer: Send + Sync + 'static {
    async fn dial(
        &self,
        session: &str,
        role: &str,
        device: &str,
        stop: CancellationToken,
    ) -> anyhow::Result<Arc<dyn Transport>>;
}

/// Dials `/preview/<org>/relay` on the configured edge coordinator.
#[derive(Clone)]
pub struct EdgeRelayDialer {
    config: signaling::Config,
}

impl EdgeRelayDialer {
    pub fn new(config: signaling::Config) -> Self {
        Self { config }
    }
}

pub fn relay_url(
    config: &signaling::Config,
    session: &str,
    role: &str,
    device: &str,
) -> anyhow::Result<reqwest::Url> {
    let mut url = reqwest::Url::parse(&config.edge_url)?;
    let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
    url.set_scheme(scheme)
        .map_err(|_| anyhow::anyhow!("invalid preview relay URL"))?;
    url.set_path(&format!("/preview/{}/relay", config.org_id));
    url.query_pairs_mut()
        .clear()
        .append_pair("session", session)
        .append_pair("role", role)
        .append_pair("device", device);
    Ok(url)
}

#[async_trait::async_trait]
impl RelayDialer for EdgeRelayDialer {
    async fn dial(
        &self,
        session: &str,
        role: &str,
        device: &str,
        stop: CancellationToken,
    ) -> anyhow::Result<Arc<dyn Transport>> {
        let token = self.config.tokens.token().await?;
        let url = relay_url(&self.config, session, role, device)?;
        let mut request = url.as_str().into_client_request()?;
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {token}").parse()?);

        let mut ws_config = WebSocketConfig::default();
        ws_config.max_message_size = Some(MAX_RELAY_MESSAGE);
        ws_config.max_frame_size = Some(MAX_RELAY_MESSAGE);

        let (socket, _) = tokio::select! {
            _ = stop.cancelled() => anyhow::bail!("preview relay cancelled"),
            connected = tokio::time::timeout(
                DIAL_TIMEOUT,
                tokio_tungstenite::connect_async_with_config(request, Some(ws_config), false),
            ) => connected.context("preview relay connect timed out")??,
        };

        let (mut write, mut read) = socket.split();

        // Wait for the room to pair both ends and send "ready".
        tokio::time::timeout(PAIR_TIMEOUT, async {
            loop {
                let message = tokio::select! {
                    _ = stop.cancelled() => anyhow::bail!("preview relay cancelled"),
                    msg = read.next() => msg.ok_or_else(|| anyhow::anyhow!("preview relay closed before pairing"))??,
                };
                match message {
                    Message::Text(text) if text == "ready" => return Ok(()),
                    Message::Text(text) if text == "pong" => {}
                    Message::Ping(bytes) => write.send(Message::Pong(bytes)).await?,
                    Message::Pong(_) => {}
                    Message::Close(_) => anyhow::bail!("preview relay closed before pairing"),
                    _ => anyhow::bail!("unexpected message on preview relay before pairing"),
                }
            }
        })
        .await
        .context("preview relay pairing timed out")??;

        Ok(Arc::new(WsTransport::new(write, read, stop)))
    }
}

/// [`Transport`] backed by a paired binary WebSocket connection.
pub struct WsTransport {
    write: Arc<Mutex<SplitSink<WsStream, Message>>>,
    read: Mutex<SplitStream<WsStream>>,
    stop: CancellationToken,
}

impl WsTransport {
    pub fn new(
        write: SplitSink<WsStream, Message>,
        read: SplitStream<WsStream>,
        stop: CancellationToken,
    ) -> Self {
        let write = Arc::new(Mutex::new(write));
        let keepalive_write = write.clone();
        let keepalive_stop = stop.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(PING_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval.tick().await; // skip immediate tick
            loop {
                tokio::select! {
                    _ = keepalive_stop.cancelled() => {
                        let _ = keepalive_write.lock().await.send(Message::Close(None)).await;
                        break;
                    }
                    _ = interval.tick() => {
                        if keepalive_write.lock().await.send(Message::Text("ping".into())).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Self {
            write,
            read: Mutex::new(read),
            stop,
        }
    }
}

#[async_trait::async_trait]
impl Transport for WsTransport {
    async fn send(&self, bytes: &[u8]) -> anyhow::Result<()> {
        tokio::select! {
            _ = self.stop.cancelled() => anyhow::bail!("preview relay stopped"),
            res = async {
                let mut sink = self.write.lock().await;
                sink.send(Message::Binary(bytes.to_vec().into())).await
            } => {
                res?;
                Ok(())
            }
        }
    }

    async fn receive(&self) -> anyhow::Result<Vec<u8>> {
        let mut reader = self.read.lock().await;
        loop {
            let message = tokio::select! {
                _ = self.stop.cancelled() => anyhow::bail!("preview relay stopped"),
                msg = reader.next() => msg.ok_or_else(|| anyhow::anyhow!("preview relay closed"))??,
            };
            match message {
                Message::Binary(data) => {
                    anyhow::ensure!(
                        data.len() <= MAX_MUX_FRAME,
                        "oversized preview relay frame"
                    );
                    return Ok(data.to_vec());
                }
                Message::Text(text) if text == "pong" => {}
                Message::Ping(bytes) => {
                    let mut sink = self.write.lock().await;
                    let _ = sink.send(Message::Pong(bytes)).await;
                }
                Message::Pong(_) => {}
                Message::Close(_) => anyhow::bail!("preview relay closed"),
                Message::Text(_) => anyhow::bail!("unexpected text frame on preview relay"),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::{BoxIo, Connector, Mux, PeerScoped};
    use std::sync::Mutex as StdMutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

    struct StaticToken(String);

    #[async_trait::async_trait]
    impl signaling::TokenSource for StaticToken {
        async fn token(&self) -> anyhow::Result<String> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn builds_authenticated_relay_urls() {
        let config = signaling::Config {
            edge_url: "https://edge.example".into(),
            org_id: "org-1".into(),
            tokens: Arc::new(StaticToken("tok".into())),
        };
        assert_eq!(
            relay_url(&config, "sess-1", "viewer", "iphone")
                .unwrap()
                .as_str(),
            "wss://edge.example/preview/org-1/relay?session=sess-1&role=viewer&device=iphone"
        );
        let http = signaling::Config {
            edge_url: "http://127.0.0.1:8787".into(),
            org_id: "org-1".into(),
            tokens: Arc::new(StaticToken("tok".into())),
        };
        assert_eq!(
            relay_url(&http, "sess-1", "host", "dan-srv")
                .unwrap()
                .as_str(),
            "ws://127.0.0.1:8787/preview/org-1/relay?session=sess-1&role=host&device=dan-srv"
        );
    }

    struct RecordingProxyConnector {
        seen: Arc<StdMutex<Vec<(Option<String>, String)>>>,
    }

    #[async_trait::async_trait]
    impl Connector for RecordingProxyConnector {
        async fn connect(&self, service: &str) -> anyhow::Result<BoxIo> {
            self.connect_from(None, service).await
        }

        async fn connect_from(&self, peer: Option<&str>, service: &str) -> anyhow::Result<BoxIo> {
            anyhow::ensure!(peer.is_some(), "unauthenticated peer");
            self.seen
                .lock()
                .unwrap()
                .push((peer.map(str::to_owned), service.to_owned()));
            let (client, server) = tokio::io::duplex(64 * 1024);
            tokio::spawn(async move {
                let (mut r, mut w) = tokio::io::split(server);
                let _ = tokio::io::copy(&mut r, &mut w).await;
            });
            Ok(Box::new(client))
        }
    }

    struct Refuse;

    #[async_trait::async_trait]
    impl Connector for Refuse {
        async fn connect(&self, _service: &str) -> anyhow::Result<BoxIo> {
            anyhow::bail!("viewer does not serve")
        }
    }

    #[tokio::test]
    async fn mux_over_ws_relay_forwards_proxy_stream_with_authenticated_peer() {
        // Minimal local WebSocket relay server mimicking PreviewRoom /preview/<org>/relay.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_auth = Arc::new(StdMutex::new(Vec::<(String, String)>::new()));
        let auth_log = seen_auth.clone();

        let server_task = tokio::spawn(async move {
            let (tcp1, _) = listener.accept().await.unwrap();
            let log1 = auth_log.clone();
            let ws1 = tokio_tungstenite::accept_hdr_async(tcp1, move |req: &Request, resp: Response| {
                let auth = req
                    .headers()
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                log1.lock().unwrap().push((req.uri().to_string(), auth));
                Ok(resp)
            })
            .await
            .unwrap();
            let (tcp2, _) = listener.accept().await.unwrap();
            let log2 = auth_log.clone();
            let ws2 = tokio_tungstenite::accept_hdr_async(tcp2, move |req: &Request, resp: Response| {
                let auth = req
                    .headers()
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                log2.lock().unwrap().push((req.uri().to_string(), auth));
                Ok(resp)
            })
            .await
            .unwrap();

            let (mut w1, mut r1) = ws1.split();
            let (mut w2, mut r2) = ws2.split();
            w1.send(Message::Text("ready".into())).await.unwrap();
            w2.send(Message::Text("ready".into())).await.unwrap();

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

        let config = signaling::Config {
            edge_url: format!("http://{addr}"),
            org_id: "org-1".into(),
            tokens: Arc::new(StaticToken("secret-jwt".into())),
        };
        let dialer = EdgeRelayDialer::new(config);
        let stop = CancellationToken::new();

        let (viewer_transport, host_transport) = tokio::try_join!(
            dialer.dial("sess-proxy", "viewer", "iphone-1", stop.child_token()),
            dialer.dial("sess-proxy", "host", "dan-srv", stop.child_token()),
        )
        .unwrap();

        let seen = Arc::new(StdMutex::new(Vec::new()));
        let host_connector = Arc::new(PeerScoped::new(
            "iphone-1",
            Arc::new(RecordingProxyConnector { seen: seen.clone() }),
        ));
        let host_mux = Mux::start(host_transport, host_connector, false, stop.child_token());
        let viewer_mux = Mux::start(viewer_transport, Arc::new(Refuse), true, stop.child_token());

        let mut stream = viewer_mux
            .open("proxy:localhost:3000", false)
            .await
            .unwrap();
        let payload = b"GET / HTTP/1.1\r\nHost: localhost:3000\r\n\r\n";
        stream.write_all(payload).await.unwrap();
        stream.shutdown().await.unwrap();
        let mut echoed = Vec::new();
        stream.read_to_end(&mut echoed).await.unwrap();
        assert_eq!(echoed, payload);

        assert_eq!(
            *seen.lock().unwrap(),
            vec![(Some("iphone-1".into()), "proxy:localhost:3000".into())]
        );
        let auths = seen_auth.lock().unwrap().clone();
        assert_eq!(auths.len(), 2);
        assert!(auths.iter().all(|(_, auth)| auth == "Bearer secret-jwt"));
        assert!(auths
            .iter()
            .any(|(uri, _)| uri == "/preview/org-1/relay?session=sess-proxy&role=viewer&device=iphone-1"));
        assert!(auths
            .iter()
            .any(|(uri, _)| uri == "/preview/org-1/relay?session=sess-proxy&role=host&device=dan-srv"));

        stop.cancel();
        viewer_mux.close();
        host_mux.close();
        server_task.abort();
    }
}
