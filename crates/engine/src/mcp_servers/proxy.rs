//! Engine-local reverse proxy for OAuth and bearer MCP servers.
//!
//! A run's descriptor for such a server points at
//! `http://127.0.0.1:{ipc port}/mcp-proxy/{server id}{upstream path}` and
//! carries only the engine's agent-scoped IPC token. The agent never holds
//! the upstream bearer: each forwarded request is given the credential stored
//! at that moment, so a refresh (and an authorization server revoking the
//! previous access token when it issues the next one, as Plain does) never
//! strands a running session.
//!
//! Served on the IPC listener itself ([`zeron_rpc::LocalHttp`]): the same
//! port, the same Origin rejection and the same constant-time bearer check as
//! the WebSocket RPC. Requests reach only the configured server's origin.

use std::convert::Infallible;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use futures::{Stream, StreamExt, TryStreamExt};
use http_body_util::{BodyExt, Full, Limited, StreamBody, combinators::UnsyncBoxBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use zeron_harness::mcp_client::{acp_descriptor, resolved_headers};
use zeron_proto::mcp::{McpConnectionKind, McpHttpTransport, McpServerPublic, McpServerSecrets};
use zeron_rpc::ipc_auth::IpcTokens;

use super::RefreshError;

/// Path prefix the IPC listener hands to this proxy.
pub const PATH_PREFIX: &str = "/mcp-proxy/";

/// MCP requests are JSON-RPC messages; the whole body is held so a request
/// the upstream refused with 401 can be sent again after a refresh.
const MAX_REQUEST_BODY: usize = 16 * 1024 * 1024;

type Body = UnsyncBoxBody<Bytes, std::io::Error>;

/// Where a run reaches the proxy: this engine's served IPC port and the
/// agent-scoped token its listener accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpProxyEndpoint {
    pub port: u16,
    pub token: String,
}

/// Whether runs reach `server` through the proxy: OAuth servers, and network
/// servers whose only secret is the `Authorization` header (a bearer, or a
/// stored header of that name). Servers with other secret headers, and ones
/// with no secret at all, are handed to the agent as before.
pub fn proxied(server: &McpServerPublic, secrets: &McpServerSecrets) -> bool {
    if !path_safe_id(&server.id) || upstream_url(server).is_err() {
        return false;
    }
    match server.kind {
        McpConnectionKind::Oauth => true,
        McpConnectionKind::Network => {
            let is_auth = |k: &String| k.eq_ignore_ascii_case("authorization");
            let bearer = secrets
                .bearer
                .as_deref()
                .is_some_and(|b| !b.trim().is_empty());
            (bearer || secrets.headers.keys().any(is_auth)) && secrets.headers.keys().all(is_auth)
        }
        McpConnectionKind::Local => false,
    }
}

/// The ACP descriptor for a proxied server: its usual name and transport, the
/// local URL, and the IPC token as its only header.
pub(super) fn descriptor(
    proxy: &McpProxyEndpoint,
    server: &McpServerPublic,
) -> Result<serde_json::Value, String> {
    let mut desc = acp_descriptor(server, &McpServerSecrets::default())?;
    desc["url"] = serde_json::json!(local_url(proxy.port, server)?);
    desc["headers"] = serde_json::json!([
        { "name": "Authorization", "value": format!("Bearer {}", proxy.token) }
    ]);
    Ok(desc)
}

/// The upstream URL's path and query, under this server's proxy prefix, so
/// relative URLs the server hands out (an SSE `endpoint`) resolve the same.
fn local_url(port: u16, server: &McpServerPublic) -> Result<String, String> {
    let upstream = upstream_url(server)?;
    let mut path = upstream.path().to_string();
    if let Some(query) = upstream.query() {
        path.push('?');
        path.push_str(query);
    }
    Ok(format!(
        "http://127.0.0.1:{port}{}{path}",
        prefix(&server.id)
    ))
}

fn prefix(id: &str) -> String {
    format!("{PATH_PREFIX}{id}")
}

fn path_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn upstream_url(server: &McpServerPublic) -> Result<reqwest::Url, String> {
    let raw = server
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "url is required".to_string())?;
    let url = reqwest::Url::parse(raw).map_err(|e| format!("bad url: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("url must be http(s) with a host".into());
    }
    Ok(url)
}

/// The proxy as the IPC listener's HTTP route.
pub struct McpProxy;

#[async_trait::async_trait]
impl zeron_rpc::LocalHttp for McpProxy {
    fn claims(&self, path: &str) -> bool {
        path.starts_with(PATH_PREFIX)
    }

    async fn serve(&self, stream: TcpStream, tokens: Arc<IpcTokens>) {
        let service = hyper::service::service_fn(move |request| {
            let tokens = tokens.clone();
            async move { Ok::<_, Infallible>(handle(request, &tokens).await) }
        });
        if let Err(err) = hyper::server::conn::http1::Builder::new()
            .serve_connection(TokioIo::new(stream), service)
            .await
        {
            tracing::debug!(error = %err, "mcp-proxy: connection ended");
        }
    }
}

async fn handle(request: Request<Incoming>, tokens: &IpcTokens) -> Response<Body> {
    // A browser page can reach loopback; it always says where it came from.
    if request.headers().contains_key(header::ORIGIN) {
        return reply(StatusCode::FORBIDDEN, "origin not allowed on local IPC");
    }
    let presented = request
        .headers()
        .get(header::AUTHORIZATION)
        .map(HeaderValue::as_bytes);
    if zeron_rpc::ipc_auth::bearer_scope(tokens, presented).is_none() {
        tracing::warn!(
            presented = presented.is_some(),
            "mcp-proxy: refusing a request without the engine's IPC token"
        );
        return reply(StatusCode::UNAUTHORIZED, "missing or wrong IPC token");
    }
    let Some(target) = request
        .uri()
        .path_and_query()
        .and_then(|pq| pq.as_str().strip_prefix(PATH_PREFIX))
        .map(str::to_owned)
    else {
        return reply(StatusCode::NOT_FOUND, "not an MCP proxy path");
    };
    let (id, rest) = match target.find(['/', '?']) {
        Some(at) => target.split_at(at),
        None => (target.as_str(), ""),
    };
    let Some((store, server, secrets)) = super::store_holding(id).and_then(|store| {
        store
            .get(id)
            .map(|(server, secrets)| (store, server, secrets))
    }) else {
        return reply(StatusCode::NOT_FOUND, "unknown MCP server");
    };
    if !server.enabled || !proxied(&server, &secrets) {
        return reply(StatusCode::NOT_FOUND, "MCP server is not proxied");
    }
    let Ok(upstream) = upstream_url(&server) else {
        return reply(StatusCode::BAD_GATEWAY, "MCP server has no usable url");
    };
    let origin = upstream.origin().ascii_serialization();
    let target_url = match rest.as_bytes().first() {
        Some(b'/') => format!("{origin}{rest}"),
        _ => format!("{origin}/{rest}"),
    };

    let (parts, body) = request.into_parts();
    let body = match Limited::new(body, MAX_REQUEST_BODY).collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(_) => return reply(StatusCode::PAYLOAD_TOO_LARGE, "request body too large"),
    };
    let mut headers = parts.headers;
    strip_hop_headers(&mut headers);
    for name in [
        header::HOST,
        header::AUTHORIZATION,
        header::CONTENT_LENGTH,
        // Bytes pass through untouched (an SSE `endpoint` aside), so ask for
        // them uncompressed.
        header::ACCEPT_ENCODING,
    ] {
        headers.remove(name);
    }

    let oauth = server.kind == McpConnectionKind::Oauth;
    let mut refreshed = false;
    loop {
        let secrets = store.get(id).map(|(_, s)| s).unwrap_or_default();
        let sent = secrets
            .oauth
            .as_ref()
            .map(|t| t.access_token.clone())
            .unwrap_or_default();
        if oauth && sent.is_empty() {
            return needs_auth(&server);
        }
        let mut outbound = headers.clone();
        for (name, value) in resolved_headers(&secrets) {
            if let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(&value),
            ) {
                outbound.insert(name, value);
            }
        }
        let response = match client()
            .request(parts.method.clone(), &target_url)
            .headers(outbound)
            .body(body.clone())
            .send()
            .await
        {
            Ok(response) => response,
            Err(err) => {
                tracing::debug!(id = %id, error = %err, "mcp-proxy: upstream unreachable");
                return reply(
                    StatusCode::BAD_GATEWAY,
                    &format!("{} is unreachable", server.name),
                );
            }
        };
        // A 401 is a refusal before any work was done, so sending the same
        // request again with a renewed token is safe for every method.
        if oauth && response.status() == StatusCode::UNAUTHORIZED && !refreshed {
            refreshed = true;
            match store.refresh_rejected(id, &sent).await {
                Ok(()) => {
                    store.clear_oauth_backoff(id);
                    continue;
                }
                Err(RefreshError::Rejected(err)) => {
                    tracing::debug!(id = %id, error = %err, "mcp-proxy: refresh rejected");
                    store.reauth_required_once(id, &sent);
                    return needs_auth(&server);
                }
                Err(RefreshError::Unavailable(err)) => {
                    tracing::debug!(id = %id, error = %err, "mcp-proxy: token endpoint unreachable");
                    store.note_oauth_backoff(id);
                    return reply(
                        StatusCode::SERVICE_UNAVAILABLE,
                        &format!("{} sign-in could not be renewed right now", server.name),
                    );
                }
            }
        }
        return forward(response, &server, &origin);
    }
}

fn forward(response: reqwest::Response, server: &McpServerPublic, origin: &str) -> Response<Body> {
    let status = response.status();
    let mut headers = response.headers().clone();
    strip_hop_headers(&mut headers);
    // The agent cannot sign in through the proxy; a challenge would only
    // send it after the upstream's authorization server itself.
    headers.remove(header::WWW_AUTHENTICATE);
    let local = prefix(&server.id);
    if let Some(location) = headers
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| rewrite_path(v, origin, &local))
        .and_then(|v| HeaderValue::from_str(&v).ok())
    {
        headers.insert(header::LOCATION, location);
    }
    let event_stream = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim_start().starts_with("text/event-stream"));
    let legacy_sse = server.transport.unwrap_or_default() == McpHttpTransport::Sse;
    let bytes = response
        .bytes_stream()
        .map_err(std::io::Error::other)
        .try_filter(|chunk| futures::future::ready(!chunk.is_empty()));
    let body: Body = if event_stream && legacy_sse {
        headers.remove(header::CONTENT_LENGTH);
        let rewriter = EndpointRewriter::new(origin.to_string(), local);
        StreamBody::new(rewrite_endpoints(bytes, rewriter).map_ok(Frame::data)).boxed_unsync()
    } else {
        StreamBody::new(bytes.map_ok(Frame::data)).boxed_unsync()
    };
    let mut out = Response::new(body);
    *out.status_mut() = status;
    *out.headers_mut() = headers;
    out
}

fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        // No overall timeout: an SSE stream is open for as long as the agent
        // listens. Redirects go back to the agent, rewritten when they stay
        // on the server's origin, so credentials never follow one elsewhere.
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default()
    })
}

fn reply(status: StatusCode, message: &str) -> Response<Body> {
    json_reply(status, serde_json::json!({ "error": message }))
}

fn needs_auth(server: &McpServerPublic) -> Response<Body> {
    json_reply(
        StatusCode::UNAUTHORIZED,
        serde_json::json!({
            "error": "needs_auth",
            "message": format!("{} needs signing in again in Zeron (Settings → MCP).", server.name),
        }),
    )
}

fn json_reply(status: StatusCode, body: serde_json::Value) -> Response<Body> {
    let mut response = Response::new(
        Full::new(Bytes::from(body.to_string()))
            .map_err(|never: Infallible| match never {})
            .boxed_unsync(),
    );
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

fn strip_hop_headers(headers: &mut HeaderMap) {
    let nominated: Vec<String> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
        .collect();
    for name in nominated {
        headers.remove(name);
    }
    for name in [
        "connection",
        "keep-alive",
        "proxy-connection",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
    ] {
        headers.remove(name);
    }
}

/// `value` (an absolute URL on `origin`, or an absolute path) as a path under
/// `local`; `None` for anything else, which resolves correctly unchanged
/// (relative) or is not ours to touch (another origin).
fn rewrite_path(value: &str, origin: &str, local: &str) -> Option<String> {
    let path = match value.strip_prefix(origin) {
        Some("") => "/",
        Some(rest) if rest.starts_with(['/', '?', '#']) => rest,
        Some(_) => return None,
        None if value.starts_with('/') && !value.starts_with("//") => value,
        None => return None,
    };
    if path.starts_with('/') {
        Some(format!("{local}{path}"))
    } else {
        Some(format!("{local}/{path}"))
    }
}

/// Rewrites the legacy SSE transport's `endpoint` event so the agent posts
/// back through the proxy. Holds at most one partial line; every complete
/// line goes out with the chunk that finished it.
struct EndpointRewriter {
    origin: String,
    local: String,
    line: Vec<u8>,
    in_endpoint: bool,
}

impl EndpointRewriter {
    fn new(origin: String, local: String) -> Self {
        Self {
            origin,
            local,
            line: Vec::new(),
            in_endpoint: false,
        }
    }

    fn push(&mut self, chunk: &[u8]) -> Bytes {
        let mut out = Vec::with_capacity(chunk.len());
        for &byte in chunk {
            self.line.push(byte);
            if byte == b'\n' {
                let line = std::mem::take(&mut self.line);
                self.emit(&line, &mut out);
            }
        }
        Bytes::from(out)
    }

    fn finish(&mut self) -> Bytes {
        let line = std::mem::take(&mut self.line);
        let mut out = Vec::new();
        self.emit(&line, &mut out);
        Bytes::from(out)
    }

    fn emit(&mut self, line: &[u8], out: &mut Vec<u8>) {
        let content = line.strip_suffix(b"\n").unwrap_or(line);
        let content = content.strip_suffix(b"\r").unwrap_or(content);
        let ending = &line[content.len()..];
        if content.is_empty() {
            self.in_endpoint = false;
            out.extend_from_slice(line);
            return;
        }
        if let Ok(text) = std::str::from_utf8(content) {
            if sse_field(text, "event").is_some() {
                self.in_endpoint = sse_field(text, "event") == Some("endpoint");
            } else if self.in_endpoint
                && let Some(path) = sse_field(text, "data")
                    .and_then(|data| rewrite_path(data.trim(), &self.origin, &self.local))
            {
                out.extend_from_slice(format!("data: {path}").as_bytes());
                out.extend_from_slice(ending);
                return;
            }
        }
        out.extend_from_slice(line);
    }
}

fn sse_field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let value = line.strip_prefix(name)?.strip_prefix(':')?;
    Some(value.strip_prefix(' ').unwrap_or(value))
}

fn rewrite_endpoints<S>(
    inner: S,
    rewriter: EndpointRewriter,
) -> impl Stream<Item = Result<Bytes, std::io::Error>> + Send
where
    S: Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static,
{
    futures::stream::unfold(
        (inner.boxed(), rewriter, false),
        |(mut inner, mut rewriter, done)| async move {
            if done {
                return None;
            }
            match inner.next().await {
                Some(Ok(chunk)) => Some((Ok(rewriter.push(&chunk)), (inner, rewriter, false))),
                Some(Err(err)) => Some((Err(err), (inner, rewriter, true))),
                None => {
                    let rest = rewriter.finish();
                    (!rest.is_empty()).then_some((Ok(rest), (inner, rewriter, true)))
                }
            }
        },
    )
    .try_filter(|chunk| futures::future::ready(!chunk.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(kind: McpConnectionKind, url: &str) -> McpServerPublic {
        let mut server = McpServerPublic::new("srv-1", "Srv", kind);
        server.url = Some(url.into());
        server
    }

    #[test]
    fn mcp_proxy_covers_oauth_and_authorization_only_servers() {
        let oauth = server(McpConnectionKind::Oauth, "https://mcp.plain.com/mcp");
        assert!(proxied(&oauth, &McpServerSecrets::default()));

        let network = server(McpConnectionKind::Network, "https://example.com/mcp");
        assert!(
            !proxied(&network, &McpServerSecrets::default()),
            "no secret"
        );
        let bearer = McpServerSecrets {
            bearer: Some("tok".into()),
            ..Default::default()
        };
        assert!(proxied(&network, &bearer));
        let mut header = McpServerSecrets::default();
        header
            .headers
            .insert("Authorization".into(), "Bearer tok".into());
        assert!(proxied(&network, &header));
        header.headers.insert("X-Api-Key".into(), "k".into());
        assert!(!proxied(&network, &header), "another secret header");

        let mut odd = oauth.clone();
        odd.id = "a/b".into();
        assert!(
            !proxied(&odd, &McpServerSecrets::default()),
            "id unsafe in a path"
        );
    }

    #[test]
    fn mcp_proxy_url_keeps_the_upstream_path_and_query() {
        let oauth = server(McpConnectionKind::Oauth, "https://mcp.plain.com/v1/mcp?x=1");
        assert_eq!(
            local_url(4242, &oauth).unwrap(),
            "http://127.0.0.1:4242/mcp-proxy/srv-1/v1/mcp?x=1"
        );
    }

    #[test]
    fn mcp_proxy_rewrites_only_endpoint_events_across_chunks() {
        let mut rw = EndpointRewriter::new("https://up.example".into(), "/mcp-proxy/srv-1".into());
        let mut out = Vec::new();
        for chunk in [
            &b"event: endpoint\r\nda"[..],
            b"ta: /messages?sessionId=abc\r\n\r\n",
            b"event: message\ndata: /not-an-endpoint\n\n",
            b"event: endpoint\ndata: https://up.example/m?s=1\n\n",
            b"event: endpoint\ndata: https://other.example/m\n\n",
        ] {
            out.extend_from_slice(&rw.push(chunk));
        }
        out.extend_from_slice(&rw.finish());
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "event: endpoint\r\ndata: /mcp-proxy/srv-1/messages?sessionId=abc\r\n\r\n\
             event: message\ndata: /not-an-endpoint\n\n\
             event: endpoint\ndata: /mcp-proxy/srv-1/m?s=1\n\n\
             event: endpoint\ndata: https://other.example/m\n\n"
        );
    }
}
