//! MCP OAuth 2.1 + PKCE (spec 2025): discovery, dynamic client registration,
//! the token endpoint, and a loopback callback. The UI opens the browser;
//! this is not a second WorkOS stack.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;

use zeron_proto::mcp::McpOAuthTokens;

const CLIENT_NAME: &str = "Zeron";
const DEFAULT_CLIENT_ID: &str = "zeron";

/// In-flight authorization (one per server).
#[derive(Debug, Clone)]
pub struct McpOAuthPending {
    pub server_id: String,
    pub authorization_url: String,
    pub redirect_uri: String,
    pub code_verifier: String,
    pub state: String,
    pub token_endpoint: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub resource: Option<String>,
    pub revocation_endpoint: Option<String>,
}

/// Authorization-server metadata we actually use.
#[derive(Debug, Clone, Default)]
pub struct AuthServerMeta {
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub registration_endpoint: Option<String>,
    pub revocation_endpoint: Option<String>,
}

/// Everything a sign-in needs, resolved from the resource server.
#[derive(Debug, Clone, Default)]
pub struct Discovery {
    pub meta: AuthServerMeta,
    /// Canonical resource identifier for RFC 8707 `resource=`.
    pub resource: Option<String>,
    /// Scopes the resource server asked for, when it said.
    pub scope: Option<String>,
}

/// What the resource server told us in its `401` (RFC 9728 §5.1).
///
/// The MCP spec requires servers to send this and clients to use it, so it
/// outranks any metadata URL we could construct ourselves — a server whose
/// metadata does not live where the spec's path rules would put it (Plain
/// serves one document at its origin root) is still discoverable this way.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResourceChallenge {
    pub resource_metadata: Option<String>,
    pub scope: Option<String>,
}

/// Token endpoint JSON (RFC 6749).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TokenResponse {
    #[serde(default)]
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: Option<i64>,
    #[serde(default)]
    pub token_type: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub error_description: Option<String>,
}

impl TokenResponse {
    pub fn into_tokens(
        self,
        now_ms: i64,
        client_id: Option<String>,
        client_secret: Option<String>,
        token_endpoint: String,
        revocation_endpoint: Option<String>,
        resource: Option<String>,
    ) -> Result<McpOAuthTokens, String> {
        if let Some(err) = self.error {
            let detail = self.error_description.unwrap_or_default();
            return Err(if detail.is_empty() {
                err
            } else {
                format!("{err}: {detail}")
            });
        }
        if self.access_token.is_empty() {
            return Err("token endpoint returned no access_token".into());
        }
        let expires_at_ms = self
            .expires_in
            .map(|secs| now_ms + secs.saturating_mul(1000));
        Ok(McpOAuthTokens {
            access_token: self.access_token,
            refresh_token: self.refresh_token.filter(|s| !s.is_empty()),
            expires_at_ms,
            issued_at_ms: Some(now_ms),
            token_type: self.token_type,
            client_id,
            client_secret,
            token_endpoint: Some(token_endpoint),
            revocation_endpoint,
            resource,
        })
    }
}

/// PKCE S256 pair (RFC 7636).
pub fn pkce_pair() -> (String, String) {
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    bytes[16..].copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    let verifier = base64url_no_pad(&bytes);
    let digest = Sha256::digest(verifier.as_bytes());
    let challenge = base64url_no_pad(&digest);
    (verifier, challenge)
}

pub fn authorization_url(
    authorization_endpoint: &str,
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    challenge: &str,
    resource: Option<&str>,
    scope: Option<&str>,
) -> String {
    let mut url = format!(
        "{}{}response_type=code&client_id={}&redirect_uri={}&state={}&code_challenge={}&code_challenge_method=S256",
        authorization_endpoint,
        if authorization_endpoint.contains('?') {
            "&"
        } else {
            "?"
        },
        url_encode(client_id),
        url_encode(redirect_uri),
        url_encode(state),
        url_encode(challenge),
    );
    if let Some(resource) = resource.filter(|s| !s.is_empty()) {
        url.push_str("&resource=");
        url.push_str(&url_encode(resource));
    }
    if let Some(scope) = scope.filter(|s| !s.is_empty()) {
        url.push_str("&scope=");
        url.push_str(&url_encode(scope));
    }
    url
}

/// `application/x-www-form-urlencoded` body for an authorization-code exchange.
pub fn token_exchange_body(
    code: &str,
    redirect_uri: &str,
    client_id: &str,
    verifier: &str,
    resource: Option<&str>,
) -> String {
    let mut body = format!(
        "grant_type=authorization_code&code={}&redirect_uri={}&client_id={}&code_verifier={}",
        url_encode(code),
        url_encode(redirect_uri),
        url_encode(client_id),
        url_encode(verifier),
    );
    if let Some(resource) = resource.filter(|s| !s.is_empty()) {
        body.push_str("&resource=");
        body.push_str(&url_encode(resource));
    }
    body
}

pub fn refresh_body(refresh_token: &str, client_id: &str, resource: Option<&str>) -> String {
    let mut body = format!(
        "grant_type=refresh_token&refresh_token={}&client_id={}",
        url_encode(refresh_token),
        url_encode(client_id),
    );
    if let Some(resource) = resource.filter(|s| !s.is_empty()) {
        body.push_str("&resource=");
        body.push_str(&url_encode(resource));
    }
    body
}

pub async fn post_form(
    client: &reqwest::Client,
    url: &str,
    body: &str,
    client_secret: Option<&str>,
    client_id: &str,
) -> Result<TokenResponse, String> {
    post_form_detailed(client, url, body, client_secret, client_id)
        .await
        .map(|(_, parsed)| parsed)
}

/// As [`post_form`], but keeps the HTTP status so callers can tell an
/// authorization server that *rejected* a grant from one that was merely
/// having a bad day.
pub async fn post_form_detailed(
    client: &reqwest::Client,
    url: &str,
    body: &str,
    client_secret: Option<&str>,
    client_id: &str,
) -> Result<(u16, TokenResponse), String> {
    let mut req = client
        .post(url)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("accept", "application/json")
        .body(body.to_string());
    if let Some(secret) = client_secret.filter(|s| !s.is_empty()) {
        req = req.basic_auth(client_id, Some(secret));
    }
    let res = req
        .send()
        .await
        .map_err(|e| format!("token request: {e}"))?;
    let status = res.status();
    let text = res
        .text()
        .await
        .map_err(|e| format!("token response: {e}"))?;
    let parsed: TokenResponse = serde_json::from_str(&text).unwrap_or(TokenResponse {
        error: Some(format!("HTTP {status}")),
        error_description: Some(text.chars().take(240).collect()),
        ..Default::default()
    });
    if !status.is_success() && parsed.error.is_none() {
        return Err(format!(
            "HTTP {status}: {}",
            text.chars().take(240).collect::<String>()
        ));
    }
    Ok((status.as_u16(), parsed))
}

/// Protected-resource + authorization-server discovery (MCP 2025).
///
/// Asks the resource server where its metadata lives before guessing: an
/// unauthenticated request draws the `401` whose `WWW-Authenticate` names the
/// document outright. Constructed URLs are the fallback for servers that skip
/// the header, and each shape is tried because the specs disagree about where
/// the `.well-known` segment goes.
pub async fn discover(client: &reqwest::Client, resource_url: &str) -> Result<Discovery, String> {
    let resource = resource_url.trim_end_matches('/').to_string();
    let challenge = challenge(client, &resource).await;

    let mut candidates = Vec::new();
    if let Some(url) = challenge
        .resource_metadata
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        candidates.push(url.to_string());
    }
    candidates.extend(protected_resource_metadata_urls(&resource));
    candidates.dedup();
    let pr = first_json(client, &candidates).await;

    let (auth_server, resource_hint, advertised_scope) = match pr {
        Some(v) => {
            let auth = v
                .get("authorization_servers")
                .and_then(|a| a.as_array())
                .and_then(|servers| servers.first())
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let hinted = v
                .get("resource")
                .and_then(|r| r.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| resource.clone());
            let scopes = v
                .get("scopes_supported")
                .and_then(|s| s.as_array())
                .map(|list| {
                    list.iter()
                        .filter_map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .filter(|s| !s.is_empty());
            (auth, hinted, scopes)
        }
        None => (String::new(), resource.clone(), None),
    };
    let issuer = if auth_server.is_empty() {
        origin_of(&resource).unwrap_or_else(|| resource.clone())
    } else {
        auth_server.trim_end_matches('/').to_string()
    };

    let as_urls = authorization_server_metadata_urls(&issuer);
    let meta_json = first_json(client, &as_urls).await.ok_or_else(|| {
        format!(
            "OAuth discovery failed: no authorization-server metadata under {issuer} \
             (tried {}). Check the MCP URL and that the server advertises OAuth.",
            as_urls.join(", ")
        )
    })?;
    let authorization_endpoint = meta_json
        .get("authorization_endpoint")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let token_endpoint = meta_json
        .get("token_endpoint")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if authorization_endpoint.is_empty() || token_endpoint.is_empty() {
        return Err("authorization server metadata is missing endpoints".into());
    }
    Ok(Discovery {
        meta: AuthServerMeta {
            authorization_endpoint,
            token_endpoint,
            registration_endpoint: meta_json
                .get("registration_endpoint")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            revocation_endpoint: meta_json
                .get("revocation_endpoint")
                .and_then(|v| v.as_str())
                .map(str::to_string),
        },
        resource: Some(resource_hint),
        scope: challenge
            .scope
            .filter(|s| !s.is_empty())
            .or(advertised_scope)
            .or_else(|| authorization_server_scope(&meta_json)),
    })
}

/// OpenID Connect's own scopes. An authorization server lists them for every
/// client it serves, so they say nothing about what this resource needs, and
/// an MCP client registered without them is refused for asking.
const OIDC_SCOPES: &[&str] = &[
    "openid",
    "profile",
    "email",
    "offline_access",
    "address",
    "phone",
];

/// The scopes to ask for when neither the resource's `401` nor its metadata
/// named any: the authorization server's `scopes_supported`, less the OIDC
/// ones. Datadog advertises its one scope (`mcp_all`) only there, and with no
/// `scope=` at all its authorize endpoint falls back to the OIDC set and
/// refuses it.
fn authorization_server_scope(meta: &serde_json::Value) -> Option<String> {
    let scopes: Vec<&str> = meta
        .get("scopes_supported")?
        .as_array()?
        .iter()
        .filter_map(|s| s.as_str())
        .filter(|s| !s.is_empty() && !OIDC_SCOPES.contains(s))
        .collect();
    (!scopes.is_empty()).then(|| scopes.join(" "))
}

/// Draw the resource server's `401` and read what it points at. Every failure
/// here is silent: the constructed URLs still have to be tried, and a server
/// that answers something other than a challenge has simply told us nothing.
async fn challenge(client: &reqwest::Client, resource_url: &str) -> ResourceChallenge {
    let Ok(res) = client
        .get(resource_url)
        .header("accept", "application/json, text/event-stream")
        .send()
        .await
    else {
        return ResourceChallenge::default();
    };
    res.headers()
        .get(reqwest::header::WWW_AUTHENTICATE)
        .and_then(|v| v.to_str().ok())
        .map(parse_www_authenticate)
        .unwrap_or_default()
}

/// `Bearer resource_metadata="https://…", scope="openid offline_access"`.
pub fn parse_www_authenticate(header: &str) -> ResourceChallenge {
    let mut out = ResourceChallenge::default();
    for (key, value) in auth_params(header) {
        match key.as_str() {
            "resource_metadata" => out.resource_metadata = Some(value),
            "scope" => out.scope = Some(value),
            _ => {}
        }
    }
    out
}

/// The `key=value` / `key="value"` pairs of an auth-scheme challenge, with the
/// bare scheme token (`Bearer`) skipped.
fn auth_params(header: &str) -> Vec<(String, String)> {
    let bytes = header.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && !bytes[i].is_ascii_alphanumeric() && bytes[i] != b'_' {
            i += 1;
        }
        let key_start = i;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
        {
            i += 1;
        }
        if key_start == i {
            break;
        }
        let key = header[key_start..i].to_ascii_lowercase();
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i] == b' ' {
            i += 1;
        }
        let value = if bytes.get(i) == Some(&b'"') {
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i] != b'"' {
                i += 1;
            }
            let value = header[start..i].to_string();
            i = (i + 1).min(bytes.len());
            value
        } else {
            let start = i;
            while i < bytes.len() && bytes[i] != b',' && bytes[i] != b' ' {
                i += 1;
            }
            header[start..i].to_string()
        };
        out.push((key, value));
    }
    out
}

/// First candidate that answers with JSON, or `None` if none do.
async fn first_json(client: &reqwest::Client, urls: &[String]) -> Option<serde_json::Value> {
    for url in urls {
        match get_json(client, url).await {
            Ok(value) => return Some(value),
            Err(err) => tracing::debug!(%url, error = %err, "mcp oauth: metadata miss"),
        }
    }
    None
}

pub async fn maybe_register(
    client: &reqwest::Client,
    registration_endpoint: Option<&str>,
    redirect_uri: &str,
) -> Result<(String, Option<String>), String> {
    let Some(endpoint) = registration_endpoint.filter(|s| !s.is_empty()) else {
        return Ok((DEFAULT_CLIENT_ID.into(), None));
    };
    let body = serde_json::json!({
        "client_name": CLIENT_NAME,
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
        "application_type": "native",
    });
    let res = client
        .post(endpoint)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("dynamic client registration: {e}"))?;
    if !res.status().is_success() {
        // Fall back to the public client id — some servers advertise DCR but
        // reject unauthenticated registration.
        return Ok((DEFAULT_CLIENT_ID.into(), None));
    }
    let value: serde_json::Value = res
        .json()
        .await
        .map_err(|e| format!("dynamic client registration: {e}"))?;
    let client_id = value
        .get("client_id")
        .and_then(|v| v.as_str())
        .unwrap_or(DEFAULT_CLIENT_ID)
        .to_string();
    let client_secret = value
        .get("client_secret")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    Ok((client_id, client_secret))
}

async fn get_json(client: &reqwest::Client, url: &str) -> Result<serde_json::Value, String> {
    let res = client
        .get(url)
        .header("accept", "application/json")
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !res.status().is_success() {
        return Err(format!("HTTP {}", res.status()));
    }
    res.json().await.map_err(|e| e.to_string())
}

/// A resource server describes only itself, so falling back to the origin root
/// is safe — and necessary, since publishing there while the resource
/// identifier carries a path is common (Plain does exactly this).
fn protected_resource_metadata_urls(resource: &str) -> Vec<String> {
    well_known_urls(resource, &["oauth-protected-resource"], true)
}

/// RFC 8414 uses the same path-insertion rule as RFC 9728; OpenID Connect
/// Discovery appends instead, and some issuers publish only the OpenID
/// document, so both names are tried in both shapes.
///
/// No origin-root fallback here: a path on an issuer usually names a tenant,
/// and the document at the root would describe a different one.
fn authorization_server_metadata_urls(issuer: &str) -> Vec<String> {
    well_known_urls(
        issuer,
        &["oauth-authorization-server", "openid-configuration"],
        false,
    )
}

/// Candidate metadata URLs, best guess first: the spec's path-insertion, then
/// (where the caller allows it) the origin root, then plain appending — what
/// OpenID Connect does, and what a good many MCP servers actually implement.
fn well_known_urls(url: &str, names: &[&str], root_fallback: bool) -> Vec<String> {
    let trimmed = url.trim_end_matches('/');
    let origin = origin_of(trimmed).unwrap_or_else(|| trimmed.to_string());
    let path = trimmed
        .strip_prefix(&origin)
        .unwrap_or_default()
        .trim_matches('/')
        .to_string();
    let mut out = Vec::new();
    for name in names {
        if path.is_empty() {
            out.push(format!("{origin}/.well-known/{name}"));
            continue;
        }
        out.push(format!("{origin}/.well-known/{name}/{path}"));
        if root_fallback {
            out.push(format!("{origin}/.well-known/{name}"));
        }
        out.push(format!("{origin}/{path}/.well-known/{name}"));
    }
    out
}

fn origin_of(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let host = rest.split('/').next()?;
    if url.starts_with("https://") {
        Some(format!("https://{host}"))
    } else {
        Some(format!("http://{host}"))
    }
}

pub fn base64url_no_pad(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[n as usize & 63] as char);
        }
    }
    out
}

pub fn url_encode(raw: &str) -> String {
    let mut out = String::new();
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// ── Loopback callback (same shape as engine auth) ───────────────────────────

#[derive(Clone)]
pub struct OAuthLoopback {
    port: Arc<Mutex<Option<u16>>>,
    inbox: Arc<Mutex<HashMap<String, String>>>,
}

impl Default for OAuthLoopback {
    fn default() -> Self {
        Self::new()
    }
}

impl OAuthLoopback {
    pub fn new() -> Self {
        Self {
            port: Arc::new(Mutex::new(None)),
            inbox: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn ensure(&self) -> Result<u16, String> {
        let mut slot = self.port.lock().await;
        if let Some(port) = *slot {
            return Ok(port);
        }
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|e| format!("MCP OAuth callback bind failed: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("MCP OAuth callback addr: {e}"))?
            .port();
        *slot = Some(port);
        let inbox = self.inbox.clone();
        tokio::spawn(oauth_loopback_loop(listener, inbox));
        Ok(port)
    }

    pub async fn take(&self, state: &str) -> Option<String> {
        self.inbox.lock().await.remove(state)
    }

    pub fn redirect_uri(port: u16) -> String {
        format!("http://127.0.0.1:{port}/callback")
    }
}

async fn oauth_loopback_loop(
    listener: tokio::net::TcpListener,
    inbox: Arc<Mutex<HashMap<String, String>>>,
) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            break;
        };
        let inbox = inbox.clone();
        tokio::spawn(async move {
            if let Err(err) = handle_oauth_conn(stream, inbox).await {
                tracing::debug!(error = %err, "mcp oauth: callback connection failed");
            }
        });
    }
}

async fn handle_oauth_conn(
    mut stream: tokio::net::TcpStream,
    inbox: Arc<Mutex<HashMap<String, String>>>,
) -> Result<(), std::io::Error> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];
    loop {
        let n = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut chunk))
            .await
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "header read"))??;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 16 * 1024 {
            break;
        }
    }
    let head = String::from_utf8_lossy(&buf);
    let request_line = head.lines().next().unwrap_or_default();
    let target = request_line.split_whitespace().nth(1).unwrap_or("");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let (status, body) = if path != "/callback" {
        ("404 Not Found", page("Not found."))
    } else {
        let params: HashMap<String, String> = query
            .split('&')
            .filter_map(|kv| kv.split_once('='))
            .map(|(k, v)| (k.to_string(), url_decode(v)))
            .collect();
        match (params.get("code"), params.get("state"), params.get("error")) {
            (_, _, Some(err)) => {
                let desc = params.get("error_description").cloned().unwrap_or_default();
                (
                    "400 Bad Request",
                    page(&format!(
                        "Sign-in was denied ({err} {desc}). You can close this tab."
                    )),
                )
            }
            (Some(code), Some(state), None) if !code.is_empty() && !state.is_empty() => {
                inbox.lock().await.insert(state.clone(), code.clone());
                (
                    "200 OK",
                    page("Signed in. You can close this tab and return to Zeron."),
                )
            }
            _ => (
                "400 Bad Request",
                page("Invalid or expired sign-in link. Start again from Zeron."),
            ),
        }
    };
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.shutdown().await
}

fn page(message: &str) -> String {
    format!("<html><body style='font-family:sans-serif;padding:2rem'>{message}</body></html>")
}

fn url_decode(input: &str) -> String {
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = &input[i + 1..i + 3];
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_is_s256_of_verifier() {
        let (verifier, challenge) = pkce_pair();
        assert!(verifier.len() >= 32);
        let digest = Sha256::digest(verifier.as_bytes());
        assert_eq!(challenge, base64url_no_pad(&digest));
        assert!(!challenge.contains('+') && !challenge.contains('/'));
    }

    #[test]
    fn authorization_url_includes_pkce_and_resource() {
        let url = authorization_url(
            "https://auth.example/authorize",
            "zeron",
            "http://127.0.0.1:9/callback",
            "st",
            "ch",
            Some("https://mcp.example/mcp"),
            Some("mcp"),
        );
        assert!(url.contains("code_challenge=ch"));
        assert!(url.contains("code_challenge_method=S256"));
        assert!(url.contains("resource=https%3A%2F%2Fmcp.example%2Fmcp"));
        assert!(url.contains("scope=mcp"));
    }

    #[test]
    fn authorization_server_scopes_fill_in_without_the_oidc_ones() {
        let datadog = serde_json::json!({ "scopes_supported": ["mcp_all"] });
        assert_eq!(
            authorization_server_scope(&datadog).as_deref(),
            Some("mcp_all")
        );
        let oidc_only = serde_json::json!({
            "scopes_supported": ["openid", "profile", "email", "offline_access"]
        });
        assert_eq!(authorization_server_scope(&oidc_only), None);
        let mixed = serde_json::json!({ "scopes_supported": ["openid", "read", "write"] });
        assert_eq!(
            authorization_server_scope(&mixed).as_deref(),
            Some("read write")
        );
        assert_eq!(authorization_server_scope(&serde_json::json!({})), None);
    }

    #[test]
    fn token_response_maps_expires_in() {
        let tokens = TokenResponse {
            access_token: "at".into(),
            refresh_token: Some("rt".into()),
            expires_in: Some(3600),
            token_type: Some("Bearer".into()),
            ..Default::default()
        }
        .into_tokens(
            1_000,
            Some("cid".into()),
            None,
            "https://auth.example/token".into(),
            None,
            Some("https://mcp.example".into()),
        )
        .unwrap();
        assert_eq!(tokens.access_token, "at");
        assert_eq!(tokens.refresh_token.as_deref(), Some("rt"));
        assert_eq!(tokens.expires_at_ms, Some(1_000 + 3_600_000));
    }

    #[test]
    fn challenge_parses_the_header_plain_sends() {
        let parsed = parse_www_authenticate(
            r#"Bearer resource_metadata="https://mcp.plain.com/.well-known/oauth-protected-resource", scope="openid offline_access", scope_mode="require_all""#,
        );
        assert_eq!(
            parsed.resource_metadata.as_deref(),
            Some("https://mcp.plain.com/.well-known/oauth-protected-resource")
        );
        assert_eq!(parsed.scope.as_deref(), Some("openid offline_access"));
    }

    #[test]
    fn challenge_tolerates_unquoted_and_absent_params() {
        let parsed = parse_www_authenticate("Bearer realm=mcp, error=invalid_token");
        assert_eq!(parsed.resource_metadata, None);
        assert_eq!(parsed.scope, None);
        assert_eq!(
            parse_www_authenticate("Bearer"),
            ResourceChallenge::default()
        );
    }

    #[test]
    fn protected_resource_urls_try_insertion_then_root_then_append() {
        // Plain publishes at the root while its resource identifier carries a
        // path, so the root candidate is the one that has to exist.
        assert_eq!(
            protected_resource_metadata_urls("https://mcp.plain.com/mcp"),
            vec![
                "https://mcp.plain.com/.well-known/oauth-protected-resource/mcp",
                "https://mcp.plain.com/.well-known/oauth-protected-resource",
                "https://mcp.plain.com/mcp/.well-known/oauth-protected-resource",
            ]
        );
    }

    #[test]
    fn a_pathless_resource_yields_one_candidate_per_name() {
        assert_eq!(
            protected_resource_metadata_urls("https://mcp.example.com/"),
            vec!["https://mcp.example.com/.well-known/oauth-protected-resource"]
        );
    }

    #[test]
    fn authorization_server_urls_fall_back_to_openid_configuration() {
        assert_eq!(
            authorization_server_metadata_urls("https://signin.auth.plain.com/"),
            vec![
                "https://signin.auth.plain.com/.well-known/oauth-authorization-server",
                "https://signin.auth.plain.com/.well-known/openid-configuration",
            ]
        );
    }

    /// A path on an issuer names a tenant, so the origin root — which would
    /// describe some other tenant — is not a candidate.
    #[test]
    fn a_tenant_issuer_is_never_resolved_against_the_origin_root() {
        let urls = authorization_server_metadata_urls("https://login.example.com/tenant-a");
        assert_eq!(
            urls,
            vec![
                "https://login.example.com/.well-known/oauth-authorization-server/tenant-a",
                "https://login.example.com/tenant-a/.well-known/oauth-authorization-server",
                "https://login.example.com/.well-known/openid-configuration/tenant-a",
                "https://login.example.com/tenant-a/.well-known/openid-configuration",
            ]
        );
    }

    #[test]
    fn token_response_surfaces_oauth_error() {
        let err = TokenResponse {
            error: Some("invalid_grant".into()),
            error_description: Some("code expired".into()),
            ..Default::default()
        }
        .into_tokens(0, None, None, "https://x/token".into(), None, None)
        .unwrap_err();
        assert!(err.contains("invalid_grant"), "{err}");
    }
}
