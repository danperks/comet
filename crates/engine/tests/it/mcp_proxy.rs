//! The engine's MCP auth proxy (`/mcp-proxy/…` on the IPC port) against a
//! fake upstream that, like Plain, revokes the previous access token whenever
//! it issues a new one. A session the agent opened before a refresh has to
//! keep working after it, over streamable HTTP (JSON and SSE replies) and
//! the legacy SSE transport.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Full, StreamBody, combinators::UnsyncBoxBody};
use hyper::body::{Frame, Incoming};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::json;
use tokio::sync::{Notify, mpsc};
use zeron_engine::mcp_servers::{self, McpProxyEndpoint, McpStore};
use zeron_proto::HarnessId;
use zeron_proto::mcp::{
    McpConnectionKind, McpHttpTransport, McpRuntimeStatus, McpSecretPatch, McpServerPublic,
};
use zeron_rpc::ipc_auth::IpcTokens;

type Body = UnsyncBoxBody<Bytes, Infallible>;

const SESSION: &str = "sess-42";

/// An MCP server and its authorization server in one. Exactly one access
/// token is valid at a time; a refresh grant mints the next and revokes the
/// previous, and rotates the refresh token.
struct Upstream {
    base: String,
    valid: Mutex<String>,
    live_refresh: Mutex<String>,
    refresh_grants: AtomicUsize,
    reject_refresh: AtomicBool,
    /// Every header block the MCP routes were shown.
    seen: Mutex<Vec<hyper::HeaderMap>>,
    /// Lets the second event of a streamed `tools/call` reply go out.
    release: Notify,
    legacy: Mutex<HashMap<String, mpsc::UnboundedSender<String>>>,
    legacy_ids: AtomicUsize,
}

impl Upstream {
    async fn start() -> Arc<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let upstream = Arc::new(Self {
            base: format!("http://127.0.0.1:{port}"),
            valid: Mutex::new("at_0".into()),
            live_refresh: Mutex::new("rt_0".into()),
            refresh_grants: AtomicUsize::new(0),
            reject_refresh: AtomicBool::new(false),
            seen: Mutex::new(Vec::new()),
            release: Notify::new(),
            legacy: Mutex::new(HashMap::new()),
            legacy_ids: AtomicUsize::new(0),
        });
        let serving = upstream.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let upstream = serving.clone();
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(move |req| {
                        let upstream = upstream.clone();
                        async move { Ok::<_, Infallible>(upstream.handle(req).await) }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        upstream
    }

    /// Revoke the live access token without minting another, as an
    /// authorization server does when the token is refreshed elsewhere.
    fn revoke(&self) {
        *self.valid.lock().unwrap() = "revoked".into();
    }

    fn refresh_grants(&self) -> usize {
        self.refresh_grants.load(Ordering::SeqCst)
    }

    fn seen_authorization(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter_map(|h| h.get("authorization")?.to_str().ok().map(str::to_owned))
            .collect()
    }

    fn seen_any_value_containing(&self, needle: &str) -> bool {
        self.seen.lock().unwrap().iter().any(|headers| {
            headers
                .values()
                .any(|v| String::from_utf8_lossy(v.as_bytes()).contains(needle))
        })
    }

    async fn handle(self: Arc<Self>, req: Request<Incoming>) -> Response<Body> {
        let path = req.uri().path().to_string();
        let query = req.uri().query().unwrap_or("").to_string();
        let method = req.method().clone();
        let headers = req.headers().clone();
        let body = req.into_body().collect().await.unwrap().to_bytes();
        let body = String::from_utf8_lossy(&body).to_string();
        if path == "/token" {
            return self.token(&body);
        }
        self.seen.lock().unwrap().push(headers.clone());
        let authorization = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if authorization != format!("Bearer {}", self.valid.lock().unwrap()) {
            let mut response = text(StatusCode::UNAUTHORIZED, r#"{"error":"invalid_token"}"#);
            response.headers_mut().insert(
                "www-authenticate",
                hyper::header::HeaderValue::from_static("Bearer error=\"invalid_token\""),
            );
            return response;
        }
        let request: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        let rpc_id = request.get("id").cloned().unwrap_or(json!(1));
        let rpc_method = request
            .get("method")
            .and_then(|m| m.as_str())
            .unwrap_or("")
            .to_string();
        let session = headers
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        match (method.as_str(), path.as_str()) {
            ("POST", "/mcp") if rpc_method == "initialize" => {
                let mut response = text(
                    StatusCode::OK,
                    &json!({ "jsonrpc": "2.0", "id": rpc_id, "result": {
                        "protocolVersion": "2025-03-26", "capabilities": {},
                        "serverInfo": { "name": "Fake Plain", "version": "1" }
                    }})
                    .to_string(),
                );
                response
                    .headers_mut()
                    .insert("mcp-session-id", SESSION.parse().unwrap());
                response
            }
            ("POST", "/mcp") if session != SESSION => {
                text(StatusCode::NOT_FOUND, r#"{"error":"unknown session"}"#)
            }
            ("POST", "/mcp") if rpc_method == "tools/call" => {
                let wants_sse = headers
                    .get("accept")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.contains("text/event-stream"));
                assert!(wants_sse, "the client's Accept reaches the upstream");
                let (tx, rx) = mpsc::unbounded_channel::<String>();
                let _ = tx.send(
                    "id: 1\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\n"
                        .into(),
                );
                let upstream = self.clone();
                tokio::spawn(async move {
                    upstream.release.notified().await;
                    let result = json!({ "jsonrpc": "2.0", "id": rpc_id, "result": { "content": [] } });
                    let _ = tx.send(format!("id: 2\nevent: message\ndata: {result}\n\n"));
                });
                sse(rx)
            }
            ("POST", "/mcp") => text(
                StatusCode::OK,
                &json!({ "jsonrpc": "2.0", "id": rpc_id, "result": { "tools": [{ "name": "searchAccounts" }] } })
                    .to_string(),
            ),
            ("GET", "/mcp") if session == SESSION => {
                let last = headers
                    .get("last-event-id")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let (tx, rx) = mpsc::unbounded_channel::<String>();
                let _ = tx.send(format!("data: {{\"resumedAfter\":\"{last}\"}}\n\n"));
                drop(tx);
                sse(rx)
            }
            ("GET", "/sse") => {
                let id = format!("s{}", self.legacy_ids.fetch_add(1, Ordering::SeqCst));
                let (tx, rx) = mpsc::unbounded_channel::<String>();
                let _ = tx.send(format!("event: endpoint\ndata: /messages?sessionId={id}\n\n"));
                self.legacy.lock().unwrap().insert(id, tx);
                sse(rx)
            }
            ("POST", "/messages") => {
                let id = query.strip_prefix("sessionId=").unwrap_or("");
                let Some(tx) = self.legacy.lock().unwrap().get(id).cloned() else {
                    return text(StatusCode::NOT_FOUND, "{}");
                };
                let result = json!({ "jsonrpc": "2.0", "id": rpc_id, "result": { "tools": [] } });
                let _ = tx.send(format!("event: message\ndata: {result}\n\n"));
                text(StatusCode::ACCEPTED, "")
            }
            _ => text(StatusCode::NOT_FOUND, "{}"),
        }
    }

    fn token(&self, body: &str) -> Response<Body> {
        assert!(body.contains("grant_type=refresh_token"), "{body}");
        let n = self.refresh_grants.fetch_add(1, Ordering::SeqCst) + 1;
        let presented = body
            .split('&')
            .find_map(|pair| pair.strip_prefix("refresh_token="))
            .unwrap_or("")
            .to_string();
        let mut live = self.live_refresh.lock().unwrap();
        if self.reject_refresh.load(Ordering::SeqCst) || presented != *live {
            return text(
                StatusCode::BAD_REQUEST,
                r#"{"error":"invalid_grant","error_description":"refresh token revoked"}"#,
            );
        }
        let access = format!("at_{n}");
        *live = format!("rt_{n}");
        *self.valid.lock().unwrap() = access.clone();
        text(
            StatusCode::OK,
            &json!({ "access_token": access, "refresh_token": *live, "token_type": "bearer", "expires_in": 1800 })
                .to_string(),
        )
    }
}

fn text(status: StatusCode, body: &str) -> Response<Body> {
    let mut response = Response::new(Full::new(Bytes::from(body.to_string())).boxed_unsync());
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert("content-type", "application/json".parse().unwrap());
    response
}

fn sse(rx: mpsc::UnboundedReceiver<String>) -> Response<Body> {
    let stream = futures::stream::unfold(rx, |mut rx| async move {
        let event = rx.recv().await?;
        Some((Ok::<_, Infallible>(Frame::data(Bytes::from(event))), rx))
    });
    let mut response = Response::new(StreamBody::new(stream).boxed_unsync());
    response
        .headers_mut()
        .insert("content-type", "text/event-stream".parse().unwrap());
    response
}

struct NoRpc;

#[async_trait::async_trait]
impl zeron_rpc::RpcService for NoRpc {
    async fn handle(
        &self,
        method: &str,
        _params: serde_json::Value,
    ) -> Result<zeron_rpc::RpcReply, zeron_rpc::RpcError> {
        Err(zeron_rpc::RpcError::Failed(format!("{method}: not here")))
    }
}

struct Fixture {
    _tmp: tempfile::TempDir,
    upstream: Arc<Upstream>,
    store: McpStore,
    id: String,
    tokens: IpcTokens,
    port: u16,
    /// The descriptor a run hands the agent.
    descriptor: serde_json::Value,
    http: reqwest::Client,
}

impl Fixture {
    async fn start(id: &str, transport: McpHttpTransport) -> Self {
        let upstream = Upstream::start().await;
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("data");
        let store = McpStore::empty_for_tests(&data);
        let mut server = McpServerPublic::new(id, "Plain", McpConnectionKind::Oauth);
        let path = match transport {
            McpHttpTransport::Sse => "/sse",
            McpHttpTransport::StreamableHttp => "/mcp",
        };
        server.url = Some(format!("{}{path}", upstream.base));
        server.transport = Some(transport);
        store.upsert(server, McpSecretPatch::default()).unwrap();
        let secrets = json!({ "servers": { id: { "oauth": {
            "accessToken": "at_0",
            "refreshToken": "rt_0",
            "expiresAtMs": chrono::Utc::now().timestamp_millis() + 3_600_000,
            "tokenType": "bearer",
            "clientId": "client-1",
            "tokenEndpoint": format!("{}/token", upstream.base),
        }}}});
        std::fs::write(data.join("mcp-secrets.json"), secrets.to_string()).unwrap();
        let store = McpStore::empty_for_tests(&data);
        let device = format!("device-{id}");
        store.register(&device);

        let tokens = IpcTokens::generate().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        zeron_engine::serve_ipc_on(listener, tokens.clone(), Arc::new(NoRpc));

        let endpoint = McpProxyEndpoint {
            port,
            token: tokens.agent.clone(),
        };
        let cwd = tmp.path().to_string_lossy().into_owned();
        let servers = mcp_servers::scope_run(
            &device,
            "chat-1",
            HarnessId::Grok,
            &cwd,
            Some(endpoint),
            async { zeron_harness::mcp_client::scoped_user_servers() },
        )
        .await;
        assert_eq!(servers.len(), 1, "{servers:?}");
        Self {
            _tmp: tmp,
            upstream,
            store,
            id: id.to_string(),
            tokens,
            port,
            descriptor: servers[0].clone(),
            http: reqwest::Client::new(),
        }
    }

    fn url(&self) -> String {
        self.descriptor["url"].as_str().unwrap().to_string()
    }

    /// A request carrying the descriptor's headers, as the agent sends it.
    fn request(&self, method: reqwest::Method, url: &str) -> reqwest::RequestBuilder {
        let mut builder = self.http.request(method, url);
        for header in self.descriptor["headers"].as_array().unwrap() {
            builder = builder.header(
                header["name"].as_str().unwrap(),
                header["value"].as_str().unwrap(),
            );
        }
        builder
    }

    async fn rpc(&self, method: &str, session: Option<&str>) -> reqwest::Response {
        let mut builder = self
            .request(reqwest::Method::POST, &self.url())
            .header("accept", "application/json, text/event-stream")
            .header("content-type", "application/json")
            .body(json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": {} }).to_string());
        if let Some(session) = session {
            builder = builder.header("mcp-session-id", session);
        }
        builder.send().await.unwrap()
    }

    async fn initialize(&self) -> String {
        let response = self.rpc("initialize", None).await;
        assert_eq!(response.status(), 200);
        let session = response
            .headers()
            .get("mcp-session-id")
            .expect("the session id comes back through the proxy")
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(session, SESSION);
        session
    }

    fn assert_no_leaks(&self) {
        assert!(
            !self.upstream.seen_any_value_containing(&self.tokens.agent),
            "the local credential never goes upstream"
        );
        assert!(
            !self.upstream.seen_any_value_containing(&self.tokens.full),
            "nor the full IPC token"
        );
    }
}

/// Read `response` until `needle` shows up, keeping everything read so far.
async fn read_until(response: &mut reqwest::Response, seen: &mut String, needle: &str) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !seen.contains(needle) {
            let chunk = response
                .chunk()
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("stream ended before {needle:?}: {seen}"));
            seen.push_str(&String::from_utf8_lossy(&chunk));
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {needle:?}: {seen}"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_proxy_descriptor_carries_no_upstream_secret() {
    let fx = Fixture::start("proxy-desc", McpHttpTransport::StreamableHttp).await;
    let url = fx.url();
    assert_eq!(
        url,
        format!("http://127.0.0.1:{}/mcp-proxy/proxy-desc/mcp", fx.port)
    );
    let text = fx.descriptor.to_string();
    assert!(!text.contains("at_0") && !text.contains("rt_0"), "{text}");
    assert!(
        text.contains(&format!("Bearer {}", fx.tokens.agent)),
        "{text}"
    );
    assert!(
        text.contains("X-Agent-Client"),
        "the chat tag still rides along: {text}"
    );

    // Without an endpoint (no served IPC port) the run keeps today's shape.
    let direct = fx.store.enabled_acp_servers();
    assert!(direct[0].to_string().contains("Bearer at_0"));

    // A bearer-only network server is proxied too; a secretless one is not.
    let mut bearer = McpServerPublic::new("proxy-bearer", "Bearer", McpConnectionKind::Network);
    bearer.url = Some(format!("{}/mcp", fx.upstream.base));
    fx.store
        .upsert(
            bearer,
            McpSecretPatch {
                bearer: Some("static-secret-token".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let mut open = McpServerPublic::new("proxy-open", "Open", McpConnectionKind::Network);
    open.url = Some("http://127.0.0.1:1/mcp".into());
    fx.store.upsert(open, McpSecretPatch::default()).unwrap();
    let cwd = fx._tmp.path().to_string_lossy().into_owned();
    let endpoint = McpProxyEndpoint {
        port: fx.port,
        token: fx.tokens.agent.clone(),
    };
    let servers = mcp_servers::scope_run(
        "device-proxy-desc",
        "chat-1",
        HarnessId::Cursor,
        &cwd,
        Some(endpoint),
        async { zeron_harness::mcp_client::scoped_user_servers() },
    )
    .await;
    let urls: Vec<&str> = servers.iter().map(|s| s["url"].as_str().unwrap()).collect();
    assert!(
        urls.contains(&format!("http://127.0.0.1:{}/mcp-proxy/proxy-bearer/mcp", fx.port).as_str()),
        "{urls:?}"
    );
    assert!(urls.contains(&"http://127.0.0.1:1/mcp"), "{urls:?}");
    assert!(
        !serde_json::to_string(&servers)
            .unwrap()
            .contains("static-secret-token")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_proxy_session_survives_a_refresh_that_revokes_the_old_token() {
    let fx = Fixture::start("proxy-http", McpHttpTransport::StreamableHttp).await;
    let session = fx.initialize().await;

    // Zeron's background renewal lands mid-session; the upstream revokes at_0.
    fx.store.refresh_oauth(&fx.id).await.unwrap();
    assert_eq!(fx.upstream.refresh_grants(), 1);

    let response = fx.rpc("tools/list", Some(&session)).await;
    assert_eq!(response.status(), 200);
    assert!(response.text().await.unwrap().contains("searchAccounts"));
    assert_eq!(
        fx.upstream.refresh_grants(),
        1,
        "the stored token was already live"
    );
    assert_eq!(
        fx.upstream.seen_authorization().last().map(String::as_str),
        Some("Bearer at_1")
    );

    // Streamable HTTP's SSE reply streams through unbuffered: the first event
    // arrives while the upstream is still holding the second.
    let mut stream = fx.rpc("tools/call", Some(&session)).await;
    assert_eq!(stream.status(), 200);
    assert!(
        stream.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let mut seen = String::new();
    read_until(&mut stream, &mut seen, "notifications/progress").await;
    assert!(!seen.contains("\"result\""));
    fx.upstream.release.notify_one();
    read_until(&mut stream, &mut seen, "\"result\"").await;

    // The server-initiated stream resumes with Last-Event-ID.
    let mut resumed = fx
        .request(reqwest::Method::GET, &fx.url())
        .header("accept", "text/event-stream")
        .header("mcp-session-id", &session)
        .header("last-event-id", "2")
        .send()
        .await
        .unwrap();
    assert_eq!(resumed.status(), 200);
    let mut seen = String::new();
    read_until(&mut resumed, &mut seen, "resumedAfter\":\"2\"").await;

    fx.assert_no_leaks();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_proxy_refreshes_once_on_a_mid_session_401_and_retries() {
    let fx = Fixture::start("proxy-401", McpHttpTransport::StreamableHttp).await;
    let session = fx.initialize().await;

    // Revoked out from under us (the stored token still looks live).
    fx.upstream.revoke();
    let (a, b, c) = tokio::join!(
        fx.rpc("tools/list", Some(&session)),
        fx.rpc("tools/list", Some(&session)),
        fx.rpc("tools/list", Some(&session)),
    );
    for response in [a, b, c] {
        assert_eq!(response.status(), 200);
        assert!(response.headers().get("www-authenticate").is_none());
    }
    assert_eq!(
        fx.upstream.refresh_grants(),
        1,
        "concurrent 401s share one refresh through the gate"
    );
    assert!(super_secrets_hold(&fx, "at_1"));
    fx.assert_no_leaks();
}

fn super_secrets_hold(fx: &Fixture, token: &str) -> bool {
    fx.store
        .secrets_json()
        .unwrap()
        .contains(&format!("\"accessToken\": \"{token}\""))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_proxy_rejected_refresh_answers_401_and_marks_needs_auth_once() {
    let fx = Fixture::start("proxy-auth", McpHttpTransport::StreamableHttp).await;
    let session = fx.initialize().await;
    fx.upstream.reject_refresh.store(true, Ordering::SeqCst);
    fx.upstream.revoke();

    let response = fx.rpc("tools/list", Some(&session)).await;
    assert_eq!(response.status(), 401);
    assert!(response.headers().get("www-authenticate").is_none());
    assert!(response.text().await.unwrap().contains("needs_auth"));
    assert_eq!(fx.upstream.refresh_grants(), 1);
    let view = fx.store.view(&fx.id).unwrap();
    assert_eq!(view.server.last_status, Some(McpRuntimeStatus::NeedsAuth));
    assert!(
        !super_secrets_hold(&fx, "at_0"),
        "the dead credential is forgotten"
    );

    // Signed out now: answered locally, with no second grant attempt.
    let again = fx.rpc("tools/list", Some(&session)).await;
    assert_eq!(again.status(), 401);
    assert_eq!(fx.upstream.refresh_grants(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_proxy_requires_the_local_credential() {
    let fx = Fixture::start("proxy-cred", McpHttpTransport::StreamableHttp).await;
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize" }).to_string();
    let before = fx.upstream.seen_authorization().len();

    let bare = fx
        .http
        .post(fx.url())
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(bare.status(), 401);
    let wrong = fx
        .http
        .post(fx.url())
        .bearer_auth("0".repeat(64))
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 401);
    let upstream_token = fx
        .http
        .post(fx.url())
        .bearer_auth("at_0")
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(
        upstream_token.status(),
        401,
        "the upstream token is not a local credential"
    );
    let browser = fx
        .request(reqwest::Method::POST, &fx.url())
        .header("origin", "https://evil.example")
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(browser.status(), 403);
    let unknown = fx
        .request(
            reqwest::Method::POST,
            &format!("http://127.0.0.1:{}/mcp-proxy/nope/mcp", fx.port),
        )
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), 404);

    let new_upstream_auth: Vec<String> = fx.upstream.seen_authorization()[before..]
        .iter()
        .filter(|auth| !auth.ends_with("at_0"))
        .cloned()
        .collect();
    assert!(new_upstream_auth.is_empty(), "{new_upstream_auth:?}");
    fx.assert_no_leaks();

    // The WebSocket RPC on the same port still answers its own clients.
    let ws = zeron_rpc::connect_ws(
        &format!("ws://127.0.0.1:{}", fx.port),
        Some(&fx.tokens.full),
    )
    .await;
    assert!(ws.is_ok(), "{:?}", ws.err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_proxy_legacy_sse_session_survives_a_refresh() {
    let fx = Fixture::start("proxy-sse", McpHttpTransport::Sse).await;
    assert_eq!(fx.descriptor["type"], "sse");
    let mut events = fx
        .request(reqwest::Method::GET, &fx.url())
        .header("accept", "text/event-stream")
        .send()
        .await
        .unwrap();
    assert_eq!(events.status(), 200);
    let mut seen = String::new();
    read_until(&mut events, &mut seen, "\n\n").await;
    let endpoint = seen
        .lines()
        .find_map(|line| line.strip_prefix("data: "))
        .unwrap()
        .to_string();
    assert!(
        endpoint.starts_with("/mcp-proxy/proxy-sse/messages?sessionId="),
        "the endpoint event points back through the proxy: {endpoint}"
    );

    fx.store.refresh_oauth(&fx.id).await.unwrap();

    let posted = fx
        .request(
            reqwest::Method::POST,
            &format!("http://127.0.0.1:{}{endpoint}", fx.port),
        )
        .header("content-type", "application/json")
        .body(json!({ "jsonrpc": "2.0", "id": 9, "method": "tools/list" }).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(posted.status(), 202);
    read_until(&mut events, &mut seen, "\"id\":9").await;
    assert_eq!(
        fx.upstream.seen_authorization().last().map(String::as_str),
        Some("Bearer at_1")
    );
    fx.assert_no_leaks();
}
