//! Device keys for a self-hosted edge (`AUTH_MODE=device-keys`, or the
//! `AUTH_MODE=none` transition with `DEVICE_AUTH_SECRET` set; see
//! edge/src/device-keys.ts).
//!
//! The engine keeps one Ed25519 key pair per data dir
//! (`{data_dir}/device-key.pkcs8`, 0600) and registers its public half once,
//! with the operator's `ZERON_BOOTSTRAP_TOKEN` or a single-use
//! `ZERON_PAIR_CODE`. Bearers are `zd1.*` tokens the edge mints for a signed
//! `nonce\ntimestamp\norigin`, cached and replaced 60s before they expire.
//!
//! Under `none` the edge still serves callers without a bearer, so a device
//! that isn't registered yet carries on unauthenticated
//! ([`DeviceKeys::required`] is false). Under `device-keys` it must not.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine as _;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde::{Deserialize, Serialize};
use zeron_rpc::TokenError;

use super::{lock, write_private};
use crate::http_error::describe_http_error;

/// Replace a cached bearer when it has less than this left.
pub const REFRESH_MARGIN_SECS: i64 = 60;
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
pub const KEY_FILE: &str = "device-key.pkcs8";

/// How this engine enrols its key, read once from the environment
/// (`ZERON_BOOTSTRAP_TOKEN` wins over `ZERON_PAIR_CODE`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Enrollment {
    pub bootstrap_token: Option<String>,
    pub pair_code: Option<String>,
}

impl Enrollment {
    pub fn from_env() -> Self {
        let var = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        Self {
            bootstrap_token: var("ZERON_BOOTSTRAP_TOKEN"),
            pair_code: var("ZERON_PAIR_CODE"),
        }
    }
}

/// This data dir's key pair.
pub struct DeviceKey {
    pair: Ed25519KeyPair,
    device_id: String,
}

impl DeviceKey {
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join(KEY_FILE)
    }

    /// Read `{data_dir}/device-key.pkcs8`, or make and save a new key.
    pub fn load_or_create(data_dir: &Path) -> std::io::Result<Self> {
        let path = Self::path(data_dir);
        let der = match std::fs::read(&path) {
            Ok(der) => der,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let der = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
                    .map_err(|_| std::io::Error::other("could not generate a device key"))?;
                std::fs::create_dir_all(data_dir)?;
                let tmp = path.with_extension("pkcs8.tmp");
                write_private(&tmp, der.as_ref())?;
                std::fs::rename(&tmp, &path)?;
                der.as_ref().to_vec()
            }
            Err(error) => return Err(error),
        };
        let pair = Ed25519KeyPair::from_pkcs8_maybe_unchecked(&der).map_err(|e| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{} is not an Ed25519 key: {e}", path.display()),
            )
        })?;
        Ok(Self {
            device_id: device_id_for(pair.public_key().as_ref()),
            pair,
        })
    }

    /// Derived from the public key: one key, one id; two keys never collide.
    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    /// The raw 32-byte public key, standard base64.
    pub fn public_key_b64(&self) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.pair.public_key().as_ref())
    }

    fn sign(&self, message: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(self.pair.sign(message.as_bytes()))
    }
}

pub fn device_id_for(public_key: &[u8]) -> String {
    use sha2::Digest;
    let digest = sha2::Sha256::digest(public_key);
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("dk-{hex}")
}

/// `scheme://host[:port]` as the edge's `URL.origin` spells it.
pub fn edge_origin(edge_url: &str) -> Option<String> {
    let (scheme, rest) = edge_url.trim().split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?.to_ascii_lowercase();
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let default_port = if scheme == "https" { ":443" } else { ":80" };
    let authority = authority.strip_suffix(default_port).unwrap_or(&authority);
    Some(format!("{scheme}://{authority}"))
}

/// A `zd1.*` bearer and whose it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceToken {
    pub access_token: String,
    /// Unix seconds.
    pub expires_at: i64,
    pub user_id: String,
    pub org_id: String,
}

/// A pairing code minted for another device (`POST /v1/devices/codes`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingCode {
    pub code: String,
    pub expires_at: i64,
    pub edge_pin: Option<String>,
    pub origin: Option<String>,
}

/// Why the edge refused, with its `error` code when it sent one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub status: Option<u16>,
    pub code: String,
    pub message: String,
}

impl Refusal {
    fn transport(message: String) -> Self {
        Self {
            status: None,
            code: String::new(),
            message,
        }
    }

    /// The edge doesn't know this device (never registered, or revoked).
    pub fn unknown_device(&self) -> bool {
        self.status == Some(401) && self.code == "unknown_device"
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.status {
            Some(status) => write!(f, "{status} {}: {}", self.code, self.message),
            None => f.write_str(&self.message),
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum DeviceKeysUse {
    /// `AUTH_MODE=device-keys`: no bearer, no access.
    Required,
    /// `AUTH_MODE=none` with a secret: a bearer when this device has one.
    Transition,
}

/// The engine's side of device keys: its key, the edge, the cached bearer.
pub struct DeviceKeys {
    edge_url: String,
    key: DeviceKey,
    required: bool,
    http: reqwest::Client,
    cached: Mutex<Option<DeviceToken>>,
    gate: tokio::sync::Mutex<()>,
}

impl DeviceKeys {
    pub fn new(edge_url: &str, data_dir: &Path, mode: DeviceKeysUse) -> std::io::Result<Self> {
        Ok(Self {
            edge_url: edge_url.trim_end_matches('/').to_owned(),
            key: DeviceKey::load_or_create(data_dir)?,
            required: mode == DeviceKeysUse::Required,
            http: reqwest::Client::builder()
                .timeout(HTTP_TIMEOUT)
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            cached: Mutex::new(None),
            gate: tokio::sync::Mutex::new(()),
        })
    }

    pub fn required(&self) -> bool {
        self.required
    }

    pub fn device_id(&self) -> &str {
        self.key.device_id()
    }

    async fn post(
        &self,
        path: &str,
        body: serde_json::Value,
        headers: &[(&str, &str)],
    ) -> Result<reqwest::Response, Refusal> {
        let mut request = self
            .http
            .post(format!("{}{path}", self.edge_url))
            .json(&body);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response = request.send().await.map_err(|e| {
            Refusal::transport(format!("edge unreachable: {}", describe_http_error(e)))
        })?;
        if response.status().is_success() {
            return Ok(response);
        }
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        Err(Refusal {
            status: Some(status),
            code: parsed["error"].as_str().unwrap_or_default().to_owned(),
            message: parsed["message"]
                .as_str()
                .map_or(text.clone(), str::to_owned),
        })
    }

    fn registration(&self) -> serde_json::Value {
        let name = hostname();
        serde_json::json!({
            "deviceId": self.key.device_id(),
            "name": name,
            "platform": std::env::consts::OS,
            "publicKey": self.key.public_key_b64(),
        })
    }

    /// Register this key: with the bootstrap token when there is one, else
    /// by redeeming the pairing code. Nothing to do without either.
    pub async fn enroll(&self, enrollment: &Enrollment) -> Result<bool, Refusal> {
        if let Some(token) = &enrollment.bootstrap_token {
            self.post(
                "/v1/devices/bootstrap",
                self.registration(),
                &[("x-bootstrap-token", token)],
            )
            .await?;
            tracing::info!(device = %self.device_id(), "auth: device key registered with the bootstrap token");
            return Ok(true);
        }
        if let Some(code) = &enrollment.pair_code {
            let mut body = self.registration();
            body["code"] = serde_json::Value::String(code.clone());
            self.post("/v1/devices/pair", body, &[]).await?;
            tracing::info!(device = %self.device_id(), "auth: device key paired");
            return Ok(true);
        }
        Ok(false)
    }

    /// Sign a fresh challenge and trade it for a bearer (uncached).
    pub async fn exchange(&self) -> Result<DeviceToken, Refusal> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Reply {
            access_token: String,
            expires_at: i64,
            user_id: String,
            org_id: String,
        }
        let origin = edge_origin(&self.edge_url).ok_or_else(|| {
            Refusal::transport(format!("edge URL {:?} is not http(s)", self.edge_url))
        })?;
        let mut nonce = [0u8; 18];
        SystemRandom::new()
            .fill(&mut nonce)
            .map_err(|_| Refusal::transport("no randomness for a nonce".into()))?;
        let nonce = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(nonce);
        let timestamp = crate::now_ms() / 1000;
        let signature = self.key.sign(&format!("{nonce}\n{timestamp}\n{origin}"));
        let body = serde_json::json!({
            "deviceId": self.key.device_id(),
            "nonce": nonce,
            "timestamp": timestamp,
            "origin": origin,
            "signature": signature,
        });
        let reply: Reply = self
            .post("/v1/devices/token", body, &[])
            .await?
            .json()
            .await
            .map_err(|e| Refusal::transport(format!("malformed token reply: {e}")))?;
        Ok(DeviceToken {
            access_token: reply.access_token,
            expires_at: reply.expires_at,
            user_id: reply.user_id,
            org_id: reply.org_id,
        })
    }

    fn live(&self) -> Option<DeviceToken> {
        let now = crate::now_ms() / 1000;
        lock(&self.cached)
            .as_ref()
            .filter(|t| now < t.expires_at - REFRESH_MARGIN_SECS)
            .cloned()
    }

    /// The cached bearer, exchanged anew (one exchange at a time) when it has
    /// under [`REFRESH_MARGIN_SECS`] left.
    pub async fn token(&self) -> Result<DeviceToken, Refusal> {
        if let Some(token) = self.live() {
            return Ok(token);
        }
        let _gate = self.gate.lock().await;
        if let Some(token) = self.live() {
            return Ok(token);
        }
        let token = self.exchange().await?;
        *lock(&self.cached) = Some(token.clone());
        Ok(token)
    }

    /// [`Self::token`] as a bearer: an unknown device is signed out, any other
    /// failure passing.
    pub async fn bearer(&self) -> Result<String, TokenError> {
        match self.token().await {
            Ok(token) => Ok(token.access_token),
            Err(refusal) if refusal.unknown_device() => Err(TokenError::SignedOut),
            Err(refusal) => Err(TokenError::TemporarilyUnavailable(refusal.to_string())),
        }
    }

    #[cfg(test)]
    pub(crate) fn cached_for_tests(&self) -> &Mutex<Option<DeviceToken>> {
        &self.cached
    }

    /// A single-use code another device pairs with (`zeron://pair?v=2`).
    pub async fn mint_code(&self) -> Result<PairingCode, Refusal> {
        let bearer = self.token().await?.access_token;
        let authorization = format!("Bearer {bearer}");
        self.post(
            "/v1/devices/codes",
            serde_json::json!({}),
            &[("authorization", &authorization)],
        )
        .await?
        .json()
        .await
        .map_err(|e| Refusal::transport(format!("malformed code reply: {e}")))
    }
}

fn hostname() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .filter(|h| !h.trim().is_empty())
        .or_else(|| {
            std::process::Command::new("hostname")
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|h| h.trim().to_owned())
                .filter(|h| !h.is_empty())
        })
        .unwrap_or_else(|| "engine".into())
}

#[cfg(test)]
pub(crate) mod test_edge {
    //! A mock self-hosted edge with device keys, shared by the auth tests.
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use base64::Engine as _;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::{edge_origin, lock};

    pub const PIN: &str = "0123456789abcdef";
    pub const BOOT: &str = "boot-token";
    pub const CODE: &str = "pair-code-0123456789";

    #[derive(Clone)]
    pub struct MockEdge {
        pub url: String,
        /// `"none"` or `"device-keys"`.
        pub auth: Arc<Mutex<&'static str>>,
        pub devices: Arc<Mutex<HashMap<String, Vec<u8>>>>,
        pub exchanges: Arc<AtomicUsize>,
        pub ttl: Arc<AtomicI64>,
        /// Bearers presented to `/v1/devices/codes`.
        pub code_bearers: Arc<Mutex<Vec<String>>>,
    }

    pub async fn spawn(auth: &'static str) -> MockEdge {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let edge = MockEdge {
            url: url.clone(),
            auth: Arc::new(Mutex::new(auth)),
            devices: Arc::default(),
            exchanges: Arc::default(),
            ttl: Arc::new(AtomicI64::new(300)),
            code_bearers: Arc::default(),
        };
        let shared = edge.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let edge = shared.clone();
                tokio::spawn(async move {
                    let Some((head, body)) = read_request(&mut socket).await else {
                        return;
                    };
                    let (status, reply) = edge.answer(&head, &body).await;
                    let response = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                        reply.len()
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                });
            }
        });
        edge
    }

    async fn read_request(socket: &mut tokio::net::TcpStream) -> Option<(String, String)> {
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = socket.read(&mut buf).await.ok()?;
            if n == 0 {
                return None;
            }
            raw.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&raw).into_owned();
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let len = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                if body.len() >= len {
                    return Some((head.to_owned(), body.to_owned()));
                }
            }
        }
    }

    fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
        head.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }

    impl MockEdge {
        fn register(&self, json: &serde_json::Value) -> (u16, String) {
            let id = json["deviceId"].as_str().unwrap_or_default().to_owned();
            let key = base64::engine::general_purpose::STANDARD
                .decode(json["publicKey"].as_str().unwrap_or_default())
                .unwrap_or_default();
            lock(&self.devices).insert(id.clone(), key);
            (
                200,
                format!(r#"{{"deviceId":"{id}","userId":"dan","orgId":"home","edgePin":"{PIN}"}}"#),
            )
        }

        async fn answer(&self, head: &str, body: &str) -> (u16, String) {
            let line = head.lines().next().unwrap_or_default();
            let json: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
            let auth = *lock(&self.auth);
            if line.starts_with("GET /health") {
                let identity = if auth == "none" {
                    r#","userId":"dan","orgId":"home""#
                } else {
                    ""
                };
                return (
                    200,
                    format!(r#"{{"ok":true,"auth":"{auth}"{identity},"edgePin":"{PIN}"}}"#),
                );
            }
            if line.starts_with("POST /v1/devices/bootstrap") {
                if header(head, "x-bootstrap-token") != Some(BOOT) {
                    return (401, r#"{"error":"unauthenticated"}"#.into());
                }
                return self.register(&json);
            }
            if line.starts_with("POST /v1/devices/pair") {
                if json["code"] != CODE {
                    return (401, r#"{"error":"invalid_code"}"#.into());
                }
                return self.register(&json);
            }
            if line.starts_with("POST /v1/devices/token") {
                let n = self.exchanges.fetch_add(1, Ordering::SeqCst) + 1;
                let message = format!(
                    "{}\n{}\n{}",
                    json["nonce"].as_str().unwrap_or_default(),
                    json["timestamp"].as_i64().unwrap_or_default(),
                    json["origin"].as_str().unwrap_or_default()
                );
                let Some(key) = lock(&self.devices)
                    .get(json["deviceId"].as_str().unwrap_or_default())
                    .cloned()
                else {
                    return (401, r#"{"error":"unknown_device"}"#.into());
                };
                let signature = base64::engine::general_purpose::STANDARD
                    .decode(json["signature"].as_str().unwrap_or_default())
                    .unwrap_or_default();
                let verified =
                    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key)
                        .verify(message.as_bytes(), &signature)
                        .is_ok();
                if !verified || json["origin"].as_str() != edge_origin(&self.url).as_deref() {
                    return (401, r#"{"error":"bad_signature"}"#.into());
                }
                let exp = crate::now_ms() / 1000 + self.ttl.load(Ordering::SeqCst);
                return (
                    200,
                    format!(
                        r#"{{"accessToken":"zd1.t{n}.sig","expiresAt":{exp},"userId":"dan","orgId":"home"}}"#
                    ),
                );
            }
            if line.starts_with("POST /v1/devices/codes") {
                let bearer = header(head, "authorization").unwrap_or_default().to_owned();
                lock(&self.code_bearers).push(bearer.clone());
                if !bearer.starts_with("Bearer zd1.") {
                    return (401, r#"{"error":"unauthenticated"}"#.into());
                }
                return (
                    200,
                    format!(
                        r#"{{"code":"fresh/code+1","expiresAt":1,"edgePin":"{PIN}","origin":"{}"}}"#,
                        self.url
                    ),
                );
            }
            (404, r#"{"error":"not_found"}"#.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::test_edge::{self, BOOT, CODE};
    use super::*;

    #[test]
    fn the_key_is_made_once_and_kept_private() {
        let dir = tempfile::tempdir().unwrap();
        let first = DeviceKey::load_or_create(dir.path()).unwrap();
        let second = DeviceKey::load_or_create(dir.path()).unwrap();
        assert_eq!(first.public_key_b64(), second.public_key_b64());
        assert_eq!(first.device_id(), second.device_id());
        assert!(first.device_id().starts_with("dk-"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(DeviceKey::path(dir.path()))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::write(DeviceKey::path(dir.path()), b"junk").unwrap();
        assert!(DeviceKey::load_or_create(dir.path()).is_err());
    }

    #[test]
    fn origins_match_the_edges_url_origin() {
        assert_eq!(
            edge_origin("https://Zeron.Example:443/x").as_deref(),
            Some("https://zeron.example")
        );
        assert_eq!(
            edge_origin("http://127.0.0.1:8787").as_deref(),
            Some("http://127.0.0.1:8787")
        );
        assert_eq!(edge_origin("ftp://x"), None);
    }

    #[tokio::test]
    async fn bootstrap_then_exchange_with_a_real_signature() {
        let edge = test_edge::spawn("device-keys").await;
        let dir = tempfile::tempdir().unwrap();
        let keys = DeviceKeys::new(&edge.url, dir.path(), DeviceKeysUse::Required).unwrap();
        // Unregistered: the edge doesn't know it.
        assert!(keys.exchange().await.unwrap_err().unknown_device());
        let wrong = Enrollment {
            bootstrap_token: Some("nope".into()),
            pair_code: None,
        };
        assert_eq!(keys.enroll(&wrong).await.unwrap_err().status, Some(401));
        let enrollment = Enrollment {
            bootstrap_token: Some(BOOT.into()),
            pair_code: Some("ignored".into()),
        };
        assert!(keys.enroll(&enrollment).await.unwrap());
        let token = keys.token().await.unwrap();
        assert_eq!(
            (token.user_id.as_str(), token.org_id.as_str()),
            ("dan", "home")
        );
        assert!(token.access_token.starts_with("zd1."));
    }

    #[tokio::test]
    async fn pair_code_enrolment() {
        let edge = test_edge::spawn("device-keys").await;
        let dir = tempfile::tempdir().unwrap();
        let keys = DeviceKeys::new(&edge.url, dir.path(), DeviceKeysUse::Required).unwrap();
        assert!(!keys.enroll(&Enrollment::default()).await.unwrap());
        let bad = Enrollment {
            bootstrap_token: None,
            pair_code: Some("wrong".into()),
        };
        assert_eq!(keys.enroll(&bad).await.unwrap_err().code, "invalid_code");
        let good = Enrollment {
            bootstrap_token: None,
            pair_code: Some(CODE.into()),
        };
        assert!(keys.enroll(&good).await.unwrap());
        assert!(lock(&edge.devices).contains_key(keys.device_id()));
        keys.token().await.unwrap();
    }

    #[tokio::test]
    async fn bearers_are_cached_and_replaced_a_minute_early() {
        let edge = test_edge::spawn("device-keys").await;
        let dir = tempfile::tempdir().unwrap();
        let keys = DeviceKeys::new(&edge.url, dir.path(), DeviceKeysUse::Required).unwrap();
        keys.enroll(&Enrollment {
            bootstrap_token: Some(BOOT.into()),
            pair_code: None,
        })
        .await
        .unwrap();
        let (a, b) = tokio::join!(keys.bearer(), keys.bearer());
        assert_eq!(a.unwrap(), b.unwrap());
        assert_eq!(keys.bearer().await.unwrap(), "zd1.t1.sig");
        assert_eq!(edge.exchanges.load(Ordering::SeqCst), 1);
        // Expired as far as the cache cares: under the margin.
        lock(&keys.cached).as_mut().unwrap().expires_at =
            crate::now_ms() / 1000 + REFRESH_MARGIN_SECS - 1;
        assert_eq!(keys.bearer().await.unwrap(), "zd1.t2.sig");
        assert_eq!(edge.exchanges.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn an_unknown_device_is_signed_out_and_an_outage_is_passing() {
        let edge = test_edge::spawn("device-keys").await;
        let dir = tempfile::tempdir().unwrap();
        let keys = DeviceKeys::new(&edge.url, dir.path(), DeviceKeysUse::Required).unwrap();
        assert!(matches!(keys.bearer().await, Err(TokenError::SignedOut)));

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let gone = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let offline = DeviceKeys::new(&gone, dir.path(), DeviceKeysUse::Required).unwrap();
        assert!(matches!(
            offline.bearer().await,
            Err(TokenError::TemporarilyUnavailable(_))
        ));
    }

    #[tokio::test]
    async fn minting_a_code_presents_the_bearer() {
        let edge = test_edge::spawn("device-keys").await;
        let dir = tempfile::tempdir().unwrap();
        let keys = DeviceKeys::new(&edge.url, dir.path(), DeviceKeysUse::Required).unwrap();
        keys.enroll(&Enrollment {
            bootstrap_token: Some(BOOT.into()),
            pair_code: None,
        })
        .await
        .unwrap();
        let code = keys.mint_code().await.unwrap();
        assert_eq!(code.code, "fresh/code+1");
        assert_eq!(code.edge_pin.as_deref(), Some(test_edge::PIN));
        assert_eq!(lock(&edge.code_bearers).as_slice(), ["Bearer zd1.t1.sig"]);
    }
}
