//! Client-side loopback SOCKS5 proxy (RFC 1928 + RFC 1929) for proxied browsing.
//!
//! Binds a per-session listener on `127.0.0.1:0`, authenticates every local
//! connection with random 128-bit username/password credentials, and tunnels
//! `CONNECT` requests over [`zeron_preview::viewer::ViewerPeers`] as
//! `"proxy:<host>:<port>"` streams (with remote DNS resolution for domain
//! targets).

use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use ring::rand::{SecureRandom, SystemRandom};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use zeron_preview::mux::BoxIo;
use zeron_preview::viewer::{DirectLease, ViewerPeers};

use crate::client::Client;
use crate::error::{ClientError, Result};
use crate::{lock, read, write};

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
const REP_GENERAL_FAILURE: u8 = 0x01;
const REP_HOST_UNREACHABLE: u8 = 0x04;
const REP_CONNECTION_REFUSED: u8 = 0x05;
const REP_COMMAND_NOT_SUPPORTED: u8 = 0x07;
const REP_ATYP_NOT_SUPPORTED: u8 = 0x08;

/// Maximum time allowed for the local SOCKS5 negotiation + auth + request.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Stream service id prefix for host-side cookie sync.
pub const COOKIE_SERVICE_PREFIX: &str = "proxy-cookies:";

/// Maximum JSON payload accepted from `"proxy-cookies:<host>"` (2 MiB).
pub const MAX_COOKIE_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

/// End-to-end timeout for opening and reading `"proxy-cookies:<host>"`.
pub const COOKIE_FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum service id length accepted by [`zeron_preview::mux::Mux`].
const MAX_SERVICE_ID_BYTES: usize = 128;

/// Loopback SOCKS5 endpoint and per-session credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserProxyInfo {
    pub port: u16,
    pub username: String,
    pub password: String,
}

/// A browser cookie synced from a host device's Ora browser for proxied browsing.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BrowserCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub expires_unix: Option<f64>,
    pub secure: bool,
    pub http_only: bool,
}

#[async_trait::async_trait]
#[doc(hidden)]
pub trait StreamOpener: Send + Sync + 'static {
    async fn open(&self, device: &str, service: &str) -> anyhow::Result<BoxIo>;
    fn warm(&self, device: &str);
}

struct ViewerOpener(ViewerPeers);

#[async_trait::async_trait]
impl StreamOpener for ViewerOpener {
    async fn open(&self, device: &str, service: &str) -> anyhow::Result<BoxIo> {
        let stream = self.0.open(device, service).await?;
        Ok(Box::new(stream))
    }

    fn warm(&self, device: &str) {
        self.0.warm(device);
    }
}

/// Running loopback SOCKS5 proxy handle. Dropping it cancels the accept loop
/// and releases the [`DirectLease`].
#[doc(hidden)]
pub struct BrowserProxyHandle {
    info: BrowserProxyInfo,
    device_id: Arc<RwLock<String>>,
    opener: Arc<dyn StreamOpener>,
    _lease: Option<DirectLease>,
    cancel: CancellationToken,
}

impl BrowserProxyHandle {
    #[doc(hidden)]
    pub fn retarget(&self, device_id: String) {
        *write(&self.device_id) = device_id.clone();
        self.opener.warm(&device_id);
    }

    #[doc(hidden)]
    pub fn info(&self) -> &BrowserProxyInfo {
        &self.info
    }
}

impl Drop for BrowserProxyHandle {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn random_hex_16() -> Result<String> {
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| ClientError::Internal("failed to generate proxy credentials".into()))?;
    let mut hex = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

#[doc(hidden)]
pub async fn start_with_opener(
    opener: Arc<dyn StreamOpener>,
    device_id: String,
    lease: Option<DirectLease>,
    cancel: CancellationToken,
    spawn_on: &tokio::runtime::Handle,
) -> Result<BrowserProxyHandle> {
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0")
        .map_err(|e| ClientError::Internal(format!("failed to bind loopback SOCKS5 proxy: {e}")))?;
    std_listener
        .set_nonblocking(true)
        .map_err(|e| ClientError::Internal(format!("failed to configure loopback proxy: {e}")))?;
    let listener = {
        let _entered = spawn_on.enter();
        TcpListener::from_std(std_listener)
            .map_err(|e| ClientError::Internal(format!("failed to register loopback proxy: {e}")))?
    };
    let port = listener
        .local_addr()
        .map_err(|e| ClientError::Internal(format!("failed to read loopback proxy addr: {e}")))?
        .port();
    let username = random_hex_16()?;
    let password = random_hex_16()?;
    let info = BrowserProxyInfo {
        port,
        username: username.clone(),
        password: password.clone(),
    };
    let target_device = Arc::new(RwLock::new(device_id.clone()));
    opener.warm(&device_id);

    let accept_cancel = cancel.clone();
    let accept_opener = opener.clone();
    let accept_device = target_device.clone();
    let creds = Arc::new((username, password));
    spawn_on.spawn(async move {
        loop {
            let (socket, _) = tokio::select! {
                _ = accept_cancel.cancelled() => break,
                accepted = listener.accept() => match accepted {
                    Ok(pair) => pair,
                    Err(err) => {
                        tracing::debug!(%err, "browser proxy accept failed");
                        continue;
                    }
                },
            };
            let opener = accept_opener.clone();
            let target_device = accept_device.clone();
            let creds = creds.clone();
            let conn_cancel = accept_cancel.child_token();
            tokio::spawn(async move {
                handle_connection(socket, opener, target_device, creds, conn_cancel).await;
            });
        }
    });

    Ok(BrowserProxyHandle {
        info,
        device_id: target_device,
        opener,
        _lease: lease,
        cancel,
    })
}

async fn send_reply(stream: &mut TcpStream, rep: u8) {
    let reply = [SOCKS_VERSION, rep, 0x00, ATYP_IPV4, 0, 0, 0, 0, 0, 0];
    let _ = stream.write_all(&reply).await;
    let _ = stream.flush().await;
}

fn dial_error_reply(err: &anyhow::Error) -> u8 {
    let msg = err.to_string().to_ascii_lowercase();
    if msg.contains("refused") {
        REP_CONNECTION_REFUSED
    } else {
        REP_HOST_UNREACHABLE
    }
}

async fn socks5_handshake(
    stream: &mut TcpStream,
    expected_user: &str,
    expected_pass: &str,
) -> std::result::Result<String, ()> {
    // 1. Method negotiation (RFC 1928 §3).
    let mut header = [0u8; 2];
    stream.read_exact(&mut header).await.map_err(|_| ())?;
    if header[0] != SOCKS_VERSION {
        return Err(());
    }
    let nmethods = header[1] as usize;
    let mut methods = [0u8; 255];
    stream
        .read_exact(&mut methods[..nmethods])
        .await
        .map_err(|_| ())?;
    if !methods[..nmethods].contains(&AUTH_METHOD_USERPASS) {
        let _ = stream
            .write_all(&[SOCKS_VERSION, AUTH_METHOD_NONE_ACCEPTABLE])
            .await;
        let _ = stream.flush().await;
        return Err(());
    }
    stream
        .write_all(&[SOCKS_VERSION, AUTH_METHOD_USERPASS])
        .await
        .map_err(|_| ())?;
    stream.flush().await.map_err(|_| ())?;

    // 2. Username/password subnegotiation (RFC 1929 §2).
    let mut auth_head = [0u8; 2];
    stream.read_exact(&mut auth_head).await.map_err(|_| ())?;
    if auth_head[0] != USERPASS_VERSION {
        let _ = stream.write_all(&[USERPASS_VERSION, USERPASS_FAIL]).await;
        let _ = stream.flush().await;
        return Err(());
    }
    let ulen = auth_head[1] as usize;
    let mut uname = [0u8; 255];
    stream.read_exact(&mut uname[..ulen]).await.map_err(|_| ())?;

    let mut plen_buf = [0u8; 1];
    stream.read_exact(&mut plen_buf).await.map_err(|_| ())?;
    let plen = plen_buf[0] as usize;
    let mut passwd = [0u8; 255];
    stream
        .read_exact(&mut passwd[..plen])
        .await
        .map_err(|_| ())?;

    let user_ok = constant_time_eq(&uname[..ulen], expected_user.as_bytes());
    let pass_ok = constant_time_eq(&passwd[..plen], expected_pass.as_bytes());
    if !(user_ok && pass_ok) {
        let _ = stream.write_all(&[USERPASS_VERSION, USERPASS_FAIL]).await;
        let _ = stream.flush().await;
        return Err(());
    }
    stream
        .write_all(&[USERPASS_VERSION, USERPASS_OK])
        .await
        .map_err(|_| ())?;
    stream.flush().await.map_err(|_| ())?;

    // 3. Request (RFC 1928 §4).
    let mut req = [0u8; 4];
    stream.read_exact(&mut req).await.map_err(|_| ())?;
    if req[0] != SOCKS_VERSION {
        return Err(());
    }
    if req[1] != CMD_CONNECT {
        send_reply(stream, REP_COMMAND_NOT_SUPPORTED).await;
        return Err(());
    }
    let host = match req[3] {
        ATYP_IPV4 => {
            let mut octets = [0u8; 4];
            stream.read_exact(&mut octets).await.map_err(|_| ())?;
            Ipv4Addr::from(octets).to_string()
        }
        ATYP_DOMAIN => {
            let mut len_buf = [0u8; 1];
            stream.read_exact(&mut len_buf).await.map_err(|_| ())?;
            let len = len_buf[0] as usize;
            let mut domain = [0u8; 255];
            stream
                .read_exact(&mut domain[..len])
                .await
                .map_err(|_| ())?;
            let Ok(domain_str) = std::str::from_utf8(&domain[..len]) else {
                send_reply(stream, REP_GENERAL_FAILURE).await;
                return Err(());
            };
            if domain_str.is_empty()
                || domain_str
                    .chars()
                    .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ':' | '[' | ']'))
            {
                send_reply(stream, REP_GENERAL_FAILURE).await;
                return Err(());
            }
            // Do NOT resolve locally: forward domain verbatim so DNS runs on the host.
            domain_str.to_owned()
        }
        ATYP_IPV6 => {
            let mut octets = [0u8; 16];
            stream.read_exact(&mut octets).await.map_err(|_| ())?;
            format!("[{}]", Ipv6Addr::from(octets))
        }
        _ => {
            send_reply(stream, REP_ATYP_NOT_SUPPORTED).await;
            return Err(());
        }
    };

    let mut port_buf = [0u8; 2];
    stream.read_exact(&mut port_buf).await.map_err(|_| ())?;
    let port = u16::from_be_bytes(port_buf);
    if port == 0 {
        send_reply(stream, REP_GENERAL_FAILURE).await;
        return Err(());
    }

    Ok(format!("proxy:{host}:{port}"))
}

async fn handle_connection(
    mut client: TcpStream,
    opener: Arc<dyn StreamOpener>,
    target_device: Arc<RwLock<String>>,
    creds: Arc<(String, String)>,
    cancel: CancellationToken,
) {
    let service_id = match tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        socks5_handshake(&mut client, &creds.0, &creds.1),
    )
    .await
    {
        Ok(Ok(service_id)) => service_id,
        _ => return,
    };

    let device = read(&target_device).clone();
    let mut remote = match tokio::select! {
        _ = cancel.cancelled() => return,
        opened = opener.open(&device, &service_id) => opened,
    } {
        Ok(stream) => stream,
        Err(err) => {
            tracing::debug!(%device, %service_id, %err, "browser proxy remote open failed");
            send_reply(&mut client, dial_error_reply(&err)).await;
            return;
        }
    };

    let _ = client.set_nodelay(true);
    send_reply(&mut client, REP_SUCCEEDED).await;

    tokio::select! {
        _ = cancel.cancelled() => {}
        _ = tokio::io::copy_bidirectional(&mut client, &mut remote) => {}
    }
}

fn cookie_service_id(host: &str) -> Result<String> {
    if host.is_empty()
        || host.trim_end_matches('.').is_empty()
        || host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '*' | '/' | ':'))
    {
        return Err(ClientError::InvalidArgument(
            "invalid host for cookie fetch".into(),
        ));
    }
    let service = format!("{COOKIE_SERVICE_PREFIX}{host}");
    if service.len() > MAX_SERVICE_ID_BYTES {
        return Err(ClientError::InvalidArgument(
            "host exceeds maximum cookie service id length".into(),
        ));
    }
    Ok(service)
}

#[doc(hidden)]
pub async fn fetch_cookies_with_opener(
    opener: &dyn StreamOpener,
    device_id: &str,
    host: &str,
) -> Result<Vec<BrowserCookie>> {
    if device_id.is_empty() {
        return Err(ClientError::InvalidArgument(
            "device_id must not be empty".into(),
        ));
    }
    let service = cookie_service_id(host)?;

    tokio::time::timeout(COOKIE_FETCH_TIMEOUT, async move {
        let mut stream = opener
            .open(device_id, &service)
            .await
            .map_err(|err| ClientError::HostUnavailable(err.to_string()))?;

        let mut buf = Vec::new();
        (&mut stream)
            .take((MAX_COOKIE_RESPONSE_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .await
            .map_err(|err| ClientError::Network(format!("cookie stream read failed: {err}")))?;
        let _ = stream.shutdown().await;

        if buf.len() > MAX_COOKIE_RESPONSE_BYTES {
            return Err(ClientError::HostError(
                "cookie response exceeded 2 MiB limit".into(),
            ));
        }
        serde_json::from_slice::<Vec<BrowserCookie>>(&buf)
            .map_err(|err| ClientError::HostError(format!("invalid cookie response: {err}")))
    })
    .await
    .map_err(|_| ClientError::HostUnavailable(format!("timed out fetching cookies for {host}")))?
}

impl Client {
    async fn ensure_direct_peers(&self) -> Result<ViewerPeers> {
        let live = self.inner.live().ok_or_else(|| {
            ClientError::Unsupported("browser proxy is not available in demo mode".into())
        })?;

        // Ensure direct peers have started once a network path is available.
        match live.direct() {
            Some(peers) => Ok(peers.clone()),
            None => {
                if live.direct.get().is_none() {
                    let path = self.inner.path_gate();
                    tokio::select! {
                        _ = self.inner.cancel.cancelled() => return Err(ClientError::Closed),
                        _ = path.ready() => {}
                    }
                    let _ = live
                        .direct
                        .get_or_init(|| crate::live::direct::start(&self.inner));
                }
                live.direct().cloned().ok_or_else(|| {
                    ClientError::HostUnavailable(
                        "Direct connections to other devices aren't available".into(),
                    )
                })
            }
        }
    }

    /// Start (or retarget) the loopback SOCKS5 proxy for proxied browsing
    /// through `device_id`.
    ///
    /// If the proxy is already running, updates the target device, warms the
    /// direct peer connection, and returns the existing `{ port, username, password }`.
    pub async fn start_browser_proxy(&self, device_id: String) -> Result<BrowserProxyInfo> {
        if device_id.is_empty() {
            return Err(ClientError::InvalidArgument(
                "device_id must not be empty".into(),
            ));
        }

        // Fast path: already running — swap target device and reuse listener.
        if let Some(handle) = lock(&self.inner.browser_proxy).as_ref() {
            handle.retarget(device_id);
            return Ok(handle.info.clone());
        }

        let peers = self.ensure_direct_peers().await?;

        let lease = peers.lease();
        let opener: Arc<dyn StreamOpener> = Arc::new(ViewerOpener(peers));
        let cancel = self.inner.cancel.child_token();
        let handle = start_with_opener(
            opener,
            device_id.clone(),
            Some(lease),
            cancel,
            &crate::runtime::handle(),
        )
        .await?;

        let mut slot = lock(&self.inner.browser_proxy);
        if let Some(existing) = slot.as_ref() {
            // Another concurrent start won the race; drop our listener/lease and retarget theirs.
            existing.retarget(device_id);
            return Ok(existing.info.clone());
        }
        let info = handle.info.clone();
        *slot = Some(handle);
        Ok(info)
    }

    /// Hot-switch the active target device for subsequent SOCKS5 connections
    /// and warm the direct connection to it.
    pub fn set_browser_proxy_device(&self, device_id: String) {
        if device_id.is_empty() {
            return;
        }
        if let Some(handle) = lock(&self.inner.browser_proxy).as_ref() {
            handle.retarget(device_id);
        }
    }

    /// Stop the loopback SOCKS5 proxy, cancel its accept loop, and release its
    /// [`DirectLease`].
    pub fn stop_browser_proxy(&self) {
        lock(&self.inner.browser_proxy).take();
    }

    /// Fetch matching, non-expired cookies for `host` from `device_id`'s Ora
    /// browser over `"proxy-cookies:<host>"` (works over WebRTC direct and WSS
    /// relay fallback).
    pub async fn fetch_browser_cookies(
        &self,
        device_id: String,
        host: String,
    ) -> Result<Vec<BrowserCookie>> {
        if device_id.is_empty() {
            return Err(ClientError::InvalidArgument(
                "device_id must not be empty".into(),
            ));
        }
        let _ = cookie_service_id(&host)?;

        let peers = self.ensure_direct_peers().await?;
        let _lease = peers.lease();
        let opener = ViewerOpener(peers);
        fetch_cookies_with_opener(&opener, &device_id, &host).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_eq_checks_bytes_and_length() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secreT"));
        assert!(!constant_time_eq(b"secret", b"sec"));
    }

    #[test]
    fn maps_dial_errors_to_socks_reply_codes() {
        assert_eq!(
            dial_error_reply(&anyhow::anyhow!("Connection refused (os error 61)")),
            REP_CONNECTION_REFUSED
        );
        assert_eq!(
            dial_error_reply(&anyhow::anyhow!("proxy connect timed out")),
            REP_HOST_UNREACHABLE
        );
    }
}
