//! `SelfhostPairingInfo` (IPC): what the desktop's Settings → Devices QR
//! shows so a phone can join this engine's self-hosted edge. On an
//! `AUTH_MODE=none` edge the URL is the whole credential (every caller is the
//! edge's one identity), so the QR carries `zeron://pair?v=1&origin=…` and
//! nothing else; the phone probes `/health` itself.
//!
//! An edge with device keys (`AUTH_MODE=device-keys`, or `none` advertising an
//! `edgePin`) wants each phone to pair its own key: when this engine holds a
//! device bearer it mints a single-use code and the QR becomes
//! `zeron://pair?v=2&origin=…&code=…&pin=…` (the pin lets the phone check it
//! reached the edge the code came from). On the `none` edge a failed mint
//! falls back to the v1 link, which still works there.
//!
//! Every call re-probes `/health`, so a boot-time probe that failed (edge
//! still starting) never hides pairing for the life of the process.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use zeron_rpc::RpcError;

use super::Auth;

const PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// The edge doesn't offer URL pairing (WorkOS or dev auth), or requires
/// device keys and this engine has no bearer to mint a code with.
pub const PAIRING_UNAVAILABLE: &str = "pairing_unavailable";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingInfo {
    /// The QR payload: `zeron://pair?v=1&origin=<origin>`, or
    /// `zeron://pair?v=2&origin=<origin>&code=<code>&pin=<pin>`.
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
    edge_pin: Option<String>,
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
    let required = health.auth.as_deref() == Some("device-keys");
    let pin = health.edge_pin.clone().filter(|p| !p.trim().is_empty());
    let fallback = (auth.user_id(), auth.dev_org_id());
    let mut info = from_health(health, &edge_origin, fallback)?;
    let Some(pin) = pin else {
        return Ok(info);
    };
    let minted = match auth.device_keys() {
        Some(keys) => keys.mint_code().await.map_err(|e| e.to_string()),
        None => Err("this engine has no device key on the edge".to_owned()),
    };
    match minted {
        Ok(code) => {
            let pin = code.edge_pin.filter(|p| !p.is_empty()).unwrap_or(pin);
            info.url = v2_url(&info.origin, &code.code, &pin);
        }
        Err(error) if required => {
            tracing::warn!(%error, "pairing: could not mint a device pairing code");
            return Err(RpcError::Failed(PAIRING_UNAVAILABLE.into()));
        }
        Err(error) => tracing::info!(%error, "pairing: no device code; offering the open v1 link"),
    }
    Ok(info)
}

fn v2_url(origin: &str, code: &str, pin: &str) -> String {
    format!(
        "zeron://pair?v=2&origin={}&code={}&pin={}",
        encode_component(origin),
        encode_component(code),
        encode_component(pin)
    )
}

fn from_health(
    health: Health,
    edge_origin: &str,
    fallback: (Option<String>, Option<String>),
) -> Result<PairingInfo, RpcError> {
    if !matches!(health.auth.as_deref(), Some("none" | "device-keys")) {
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
        user_id: non_empty(health.user_id)
            .or(non_empty(fallback.0))
            .unwrap_or_else(|| "local".into()),
        org_id: non_empty(health.org_id)
            .or(non_empty(fallback.1))
            .unwrap_or_else(|| "local".into()),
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

    /// Auth as `detect` leaves it against `edge` (enrolled with the mock's
    /// bootstrap token when `enroll`).
    async fn detected(edge: &str, enroll: bool) -> (Auth, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let enrollment = crate::auth::device_key::Enrollment {
            bootstrap_token: enroll.then(|| crate::auth::device_key::test_edge::BOOT.into()),
            pair_code: None,
        };
        let auth = Auth::detect_with(AuthConfig::new(edge, dir.path()), &[], &enrollment).await;
        (auth, dir)
    }

    #[tokio::test]
    async fn a_device_keys_edge_gets_a_v2_link_with_a_fresh_code() {
        use crate::auth::device_key::test_edge;
        let edge = test_edge::spawn("device-keys").await;
        let (auth, _dir) = detected(&edge.url, true).await;
        let info = info(&auth).await.unwrap();
        assert_eq!(
            info.url,
            format!(
                "zeron://pair?v=2&origin={}&code=fresh%2Fcode%2B1&pin={}",
                encode_component(&edge.url),
                test_edge::PIN
            )
        );
        // Identity from the token, since that edge's /health has none.
        assert_eq!(
            (info.user_id.as_str(), info.org_id.as_str()),
            ("dan", "home")
        );
    }

    #[tokio::test]
    async fn a_device_keys_edge_without_a_bearer_has_no_link() {
        use crate::auth::device_key::test_edge;
        let edge = test_edge::spawn("device-keys").await;
        let (auth, _dir) = detected(&edge.url, false).await;
        let err = info(&auth).await.unwrap_err();
        assert!(
            matches!(&err, RpcError::Failed(m) if m == PAIRING_UNAVAILABLE),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn a_transition_edge_offers_v2_when_registered_and_v1_otherwise() {
        use crate::auth::device_key::test_edge;
        let edge = test_edge::spawn("none").await;
        let (unregistered, _dir) = detected(&edge.url, false).await;
        let info_v1 = info(&unregistered).await.unwrap();
        assert!(
            info_v1.url.starts_with("zeron://pair?v=1&origin="),
            "{}",
            info_v1.url
        );

        let (registered, _dir) = detected(&edge.url, true).await;
        assert!(
            info(&registered)
                .await
                .unwrap()
                .url
                .starts_with("zeron://pair?v=2&")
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
