//! `SelfhostPairingInfo` (IPC): what the desktop's Settings → Devices QR
//! shows so a phone can join this engine's self-hosted edge. On an
//! `AUTH_MODE=none` edge the URL is the whole credential (every caller is the
//! edge's one identity), so the QR carries `zeron://pair?v=1&origin=…` and
//! nothing else; the phone probes `/health` itself.
//!
//! Every call re-probes `/health`, so a boot-time probe that failed (edge
//! still starting) never hides pairing for the life of the process.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use zeron_rpc::RpcError;

use super::Auth;

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// The edge doesn't offer URL pairing (WorkOS or dev auth).
pub const PAIRING_UNAVAILABLE: &str = "pairing_unavailable";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingInfo {
    /// The QR payload: `zeron://pair?v=1&origin=<origin>`.
    pub url: String,
    /// What the phone should dial: the edge's `publicOrigin`, else the
    /// origin this engine reaches it on.
    pub origin: String,
    /// `origin` is loopback, so a phone can't reach it (set `PUBLIC_ORIGIN`).
    pub loopback: bool,
    pub user_id: String,
    pub org_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Health {
    auth: Option<String>,
    user_id: Option<String>,
    org_id: Option<String>,
    public_origin: Option<String>,
}

pub(crate) async fn info(auth: &Auth) -> Result<PairingInfo, RpcError> {
    if auth.workos_enabled() {
        return Err(RpcError::Failed(PAIRING_UNAVAILABLE.into()));
    }
    let edge = auth.inner.config.edge_url.trim_end_matches('/');
    let edge_origin = origin_of(edge)
        .ok_or_else(|| RpcError::Failed(format!("edge URL {edge:?} is not http(s)")))?;
    let health: Health = auth
        .inner
        .http
        .get(format!("{edge}/health"))
        .timeout(PROBE_TIMEOUT)
        .send()
        .await
        .map_err(|e| RpcError::Transport(format!("edge unreachable: {e}")))?
        .json()
        .await
        .map_err(|e| RpcError::Failed(format!("edge /health: {e}")))?;
    from_health(health, &edge_origin)
}

fn from_health(health: Health, edge_origin: &str) -> Result<PairingInfo, RpcError> {
    if health.auth.as_deref() != Some("none") {
        return Err(RpcError::Failed(PAIRING_UNAVAILABLE.into()));
    }
    let non_empty = |s: Option<String>| s.filter(|s| !s.trim().is_empty());
    let origin = health
        .public_origin
        .as_deref()
        .and_then(origin_of)
        .unwrap_or_else(|| edge_origin.to_owned());
    Ok(PairingInfo {
        url: format!("zeron://pair?v=1&origin={}", encode_component(&origin)),
        loopback: is_loopback(&origin),
        origin,
        user_id: non_empty(health.user_id).unwrap_or_else(|| "local".into()),
        org_id: non_empty(health.org_id).unwrap_or_else(|| "local".into()),
    })
}

/// `scheme://host[:port]` of an http(s) URL; `None` for anything else or a
/// URL carrying credentials.
fn origin_of(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let (scheme, rest) = raw.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    Some(format!("{scheme}://{}", authority.to_ascii_lowercase()))
}

fn is_loopback(origin: &str) -> bool {
    let authority = origin.split_once("://").map_or(origin, |(_, a)| a);
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    host == "localhost"
        || host.ends_with(".localhost")
        || host.starts_with("127.")
        || host == "::1"
        || host == "0.0.0.0"
}

/// Percent-encode all but RFC 3986 unreserved bytes.
fn encode_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len() * 3);
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::auth::AuthConfig;

    /// A one-route HTTP server answering every request with `body`.
    async fn serve_health(body: &'static str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = socket.read(&mut buf).await;
                let reply = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    fn auth(edge: &str) -> (Auth, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (Auth::new(AuthConfig::new(edge, dir.path())), dir)
    }

    #[tokio::test]
    async fn an_open_edge_on_loopback_pairs_but_warns() {
        let edge = serve_health(r#"{"ok":true,"auth":"none","userId":"dan","orgId":"home"}"#).await;
        let (auth, _dir) = auth(&format!("{edge}/"));
        let info = info(&auth).await.unwrap();
        assert_eq!(info.origin, edge);
        assert!(info.loopback);
        assert_eq!(
            (info.user_id.as_str(), info.org_id.as_str()),
            ("dan", "home")
        );
        assert_eq!(
            info.url,
            format!("zeron://pair?v=1&origin={}", encode_component(&edge))
        );
    }

    #[tokio::test]
    async fn public_origin_wins_over_the_engines_own_url() {
        let edge = serve_health(
            r#"{"ok":true,"auth":"none","userId":"local","orgId":"local","publicOrigin":"http://192.168.1.20:8787"}"#,
        )
        .await;
        let (auth, _dir) = auth(&edge);
        let info = info(&auth).await.unwrap();
        assert_eq!(info.origin, "http://192.168.1.20:8787");
        assert!(!info.loopback);
        assert_eq!(
            info.url,
            "zeron://pair?v=1&origin=http%3A%2F%2F192.168.1.20%3A8787"
        );
    }

    #[tokio::test]
    async fn workos_and_dev_edges_are_unavailable() {
        let edge = serve_health(r#"{"ok":true,"auth":"workos"}"#).await;
        let (auth, _dir) = auth(&edge);
        let err = info(&auth).await.unwrap_err();
        assert!(
            matches!(&err, RpcError::Failed(m) if m == PAIRING_UNAVAILABLE),
            "{err:?}"
        );

        let dir = tempfile::tempdir().unwrap();
        let mut config = AuthConfig::new(&edge, dir.path());
        config.workos_client_id = Some("client_x".into());
        let err = info(&Auth::new(config)).await.unwrap_err();
        assert!(
            matches!(&err, RpcError::Failed(m) if m == PAIRING_UNAVAILABLE),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn an_unreachable_edge_is_a_transport_error() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let edge = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let (auth, _dir) = auth(&edge);
        assert!(matches!(info(&auth).await, Err(RpcError::Transport(_))));
    }

    #[test]
    fn origins_and_loopback() {
        assert_eq!(
            origin_of("HTTPS://Zeron.Example:8787/path?q").as_deref(),
            Some("https://zeron.example:8787")
        );
        assert_eq!(origin_of("ftp://x"), None);
        assert_eq!(origin_of("https://user:pw@x"), None);
        assert_eq!(origin_of("localhost:8787"), None);
        assert!(is_loopback("http://localhost:8787"));
        assert!(is_loopback("http://127.0.0.1"));
        assert!(is_loopback("http://[::1]:8787"));
        assert!(!is_loopback("http://192.168.1.20:8787"));
        assert!(!is_loopback("https://mac.tailnet.ts.net"));
    }
}
