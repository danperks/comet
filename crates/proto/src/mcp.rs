//! User-configured MCP servers (Settings → MCP).
//!
//! Three connection kinds: local stdio, network HTTP/SSE, and OAuth-gated
//! remote. Public descriptors never carry tokens, env values, or header
//! values — those stay in the device-local secrets file.
//!
//! Enabled servers are handed to ACP agents in `session/new`. The native
//! drivers (Claude Code, Codex, Cursor, opencode) read the user's own MCP
//! config and are not given these.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// MCP settings RPC methods. All relay-forwardable (`targetDeviceId` picks
/// the device whose servers are managed): the store and its secrets live on
/// the device that runs the agents.
pub mod methods {
    /// `{}` → `[McpServerView]` from cached state; never probes.
    pub const LIST_MCP_SERVERS: &str = "ListMcpServers";
    /// `{ server: McpServerPublic, secrets?: McpSecretPatch }` → `McpServerView`.
    pub const UPSERT_MCP_SERVER: &str = "UpsertMcpServer";
    /// `{ id }` → `{ ok }`.
    pub const DELETE_MCP_SERVER: &str = "DeleteMcpServer";
    /// `{ id, enabled }` → `McpServerView`.
    pub const SET_MCP_SERVER_ENABLED: &str = "SetMcpServerEnabled";
    /// Handshake + `tools/list`, recording status, tool count and icons.
    /// `{ id }` → `McpServerView`.
    pub const TEST_MCP_SERVER: &str = "TestMcpServer";
    /// Begin a browser sign-in. `{ id }` → `McpOAuthStart`.
    pub const START_MCP_OAUTH: &str = "StartMcpOAuth";
    /// Finish a sign-in with a pasted code. `{ id, code }` → `McpServerView`.
    pub const COMPLETE_MCP_OAUTH: &str = "CompleteMcpOAuth";
    /// Whether the loopback callback has landed. `{ id }` → `McpOAuthPoll`.
    pub const POLL_MCP_OAUTH: &str = "PollMcpOAuth";
    /// Spend the refresh token now. `{ id }` → `McpServerView`.
    pub const REFRESH_MCP_OAUTH: &str = "RefreshMcpOAuth";
    /// Revoke and forget the credential. `{ id }` → `McpServerView`.
    pub const REVOKE_MCP_OAUTH: &str = "RevokeMcpOAuth";
    /// Copy servers from `~/.cursor/mcp.json` and `~/.claude.json`.
    /// `{}` → `{ imported: [McpServerView], servers: [McpServerView] }`.
    pub const IMPORT_MCP_SERVERS: &str = "ImportMcpServers";
}

/// Reply to `StartMcpOAuth`: the URL to open and the loopback it returns to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpOAuthStart {
    pub url: String,
    pub redirect_uri: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum McpOAuthPollStatus {
    Pending,
    Connected,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpOAuthPoll {
    pub status: McpOAuthPollStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// How the user connects to a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum McpConnectionKind {
    Local,
    Network,
    Oauth,
}

impl McpConnectionKind {
    pub const ALL: [Self; 3] = [Self::Local, Self::Network, Self::Oauth];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Network => "network",
            Self::Oauth => "oauth",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Local => "Local",
            Self::Network => "Network",
            Self::Oauth => "OAuth",
        }
    }

    pub fn blurb(self) -> &'static str {
        match self {
            Self::Local => "A command on this machine (stdio).",
            Self::Network => "A remote HTTP, SSE, or streamable URL.",
            Self::Oauth => "A remote server that requires login.",
        }
    }
}

/// HTTP transport hint for network / OAuth servers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum McpHttpTransport {
    #[default]
    StreamableHttp,
    Sse,
}

impl McpHttpTransport {
    pub const ALL: [Self; 2] = [Self::StreamableHttp, Self::Sse];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::StreamableHttp => "streamable-http",
            Self::Sse => "sse",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::StreamableHttp => "Streamable HTTP",
            Self::Sse => "SSE",
        }
    }

    /// ACP `session/new` `type` field for HTTP MCP servers.
    pub fn acp_type(self) -> &'static str {
        match self {
            Self::StreamableHttp => "http",
            Self::Sse => "sse",
        }
    }
}

/// Last-known connection status for the settings list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum McpRuntimeStatus {
    #[default]
    Off,
    Connecting,
    Connected,
    Error,
    NeedsAuth,
}

impl McpRuntimeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Error => "error",
            Self::NeedsAuth => "needs-auth",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Connecting => "Connecting",
            Self::Connected => "Connected",
            Self::Error => "Error",
            Self::NeedsAuth => "Sign in",
        }
    }
}

/// OAuth login state (never includes tokens).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum McpOAuthPresence {
    #[default]
    NotApplicable,
    SignedOut,
    Connected,
    Expired,
}

/// An icon a server advertised (MCP `Implementation.icons` / `Tool.icons`),
/// once Zeron has fetched and cached the bytes on the host device.
/// `file` names a blob in `{data_dir}/mcp-icons`; `src` is kept so a later
/// probe can tell "same icon" from "the server changed its mark".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpIcon {
    pub src: String,
    pub mime: String,
    pub file: String,
}

/// Icon bytes as handed to a viewer (which may be another device, so the
/// blob rides the RPC rather than a path). Base64, no data-URI prefix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpIconData {
    pub mime: String,
    pub base64: String,
}

/// Mime types Zeron will cache and render (gpui decodes all of these).
pub const MCP_ICON_MIMES: [&str; 5] = [
    "image/svg+xml",
    "image/png",
    "image/jpeg",
    "image/webp",
    "image/gif",
];

/// Whether an advertised icon mime is one Zeron can render.
pub fn mcp_icon_mime_supported(mime: &str) -> bool {
    let mime = mime.split(';').next().unwrap_or("").trim();
    MCP_ICON_MIMES
        .iter()
        .any(|known| known.eq_ignore_ascii_case(mime))
}

/// File extension for a cached icon blob.
pub fn mcp_icon_extension(mime: &str) -> &'static str {
    match mime.split(';').next().unwrap_or("").trim() {
        "image/svg+xml" => "svg",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "png",
    }
}

/// Non-secret server descriptor. Safe to persist in `mcp-servers.json` and
/// to sync across devices. Env/header *names* are listed; values are not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerPublic {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub enabled: bool,
    pub kind: McpConnectionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub header_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<McpHttpTransport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_status: Option<McpRuntimeStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_tool_count: Option<u32>,
    /// Tool names from the last probe, so a capability check is a state read
    /// rather than a handshake.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub last_tool_names: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// The server's own mark, cached on this device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<McpIcon>,
    /// Per-tool marks, for the servers that ship them (tool name → icon).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_icons: BTreeMap<String, McpIcon>,
    /// When Zeron last looked for icons (successful or not) — the lazy
    /// refresh backs off on this so opening Settings never re-probes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icons_checked_at_ms: Option<i64>,
}

impl McpServerPublic {
    pub fn new(id: impl Into<String>, name: impl Into<String>, kind: McpConnectionKind) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            enabled: true,
            kind,
            command: None,
            args: Vec::new(),
            cwd: None,
            env_names: Vec::new(),
            url: None,
            header_names: Vec::new(),
            transport: None,
            last_status: None,
            last_tool_count: None,
            last_tool_names: Vec::new(),
            last_error: None,
            icon: None,
            tool_icons: BTreeMap::new(),
            icons_checked_at_ms: None,
        }
    }

    /// The name this server is injected under (and therefore the name agents
    /// report MCP tool calls against).
    pub fn acp_name(&self) -> String {
        acp_server_name(&self.name, &self.id)
    }

    /// Drop cached probe results (keep identity + connection fields).
    pub fn without_status(&self) -> Self {
        let mut next = self.clone();
        next.last_status = None;
        next.last_tool_count = None;
        next.last_tool_names = Vec::new();
        next.last_error = None;
        next
    }

    /// Validate the non-secret shape for this kind.
    pub fn validate(&self) -> Result<(), String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("name is required".into());
        }
        match self.kind {
            McpConnectionKind::Local => {
                if self
                    .command
                    .as_deref()
                    .map(str::trim)
                    .is_none_or(str::is_empty)
                {
                    return Err("command is required for a local server".into());
                }
            }
            McpConnectionKind::Network | McpConnectionKind::Oauth => {
                let url = self
                    .url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| "url is required for a remote server".to_string())?;
                validate_mcp_url(url, self.kind == McpConnectionKind::Oauth)?;
            }
        }
        Ok(())
    }
}

/// Reject javascript:/file: and require http(s). OAuth prefers https except
/// loopback (PKCE redirect and local AS fixtures).
pub fn validate_mcp_url(raw: &str, oauth: bool) -> Result<String, String> {
    let url = validate_http_url(raw)?;
    if !oauth {
        return Ok(url);
    }
    let lower = url.to_ascii_lowercase();
    let loopback = lower.contains("://127.0.0.1")
        || lower.contains("://localhost")
        || lower.contains("://[::1]");
    if lower.starts_with("http://") && !loopback {
        return Err("OAuth MCP URLs must be https (http is only allowed on localhost)".into());
    }
    Ok(url)
}

/// `http:` / `https:` with a host; everything else (`javascript:`, `file:`,
/// `data:`, a bare word) is refused.
fn validate_http_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("url is required".into());
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("url contains invalid characters".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &trimmed["https://".len()..]
    } else if lower.starts_with("http://") {
        &trimmed["http://".len()..]
    } else {
        return Err("only http and https URLs are allowed".into());
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.split('@').next_back().unwrap_or(host);
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let host = host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host);
    if host.is_empty() || host.contains(' ') {
        return Err("url must include a host".into());
    }
    Ok(trimmed.to_string())
}

/// Secret material for one server. Never written into the public file or
/// workspace JSON.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerSecrets {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<McpOAuthTokens>,
}

impl McpServerSecrets {
    pub fn is_empty(&self) -> bool {
        self.env.is_empty()
            && self.headers.is_empty()
            && self.bearer.as_deref().is_none_or(str::is_empty)
            && self.oauth.is_none()
    }

    pub fn has_env(&self) -> bool {
        !self.env.is_empty()
    }

    pub fn has_headers(&self) -> bool {
        !self.headers.is_empty()
    }

    pub fn has_bearer(&self) -> bool {
        self.bearer.as_deref().is_some_and(|s| !s.is_empty())
    }

    pub fn oauth_presence(&self, kind: McpConnectionKind) -> McpOAuthPresence {
        if kind != McpConnectionKind::Oauth {
            return McpOAuthPresence::NotApplicable;
        }
        match &self.oauth {
            None => McpOAuthPresence::SignedOut,
            Some(tokens) if tokens.access_token.is_empty() => McpOAuthPresence::SignedOut,
            Some(tokens) if tokens.expired() => McpOAuthPresence::Expired,
            Some(_) => McpOAuthPresence::Connected,
        }
    }
}

/// Device-local OAuth tokens (MCP OAuth 2.1 / PKCE).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpOAuthTokens {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    /// When this access token was minted, in unix millis. With `expires_at_ms`
    /// it is the lifetime the renewal window is a fraction of. Absent on
    /// credentials stored before the field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issued_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revocation_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
}

impl McpOAuthTokens {
    pub fn expired(&self) -> bool {
        match self.expires_at_ms {
            Some(ms) => {
                let now = chrono::Utc::now().timestamp_millis();
                // Refresh a minute early.
                ms <= now + 60_000
            }
            None => false,
        }
    }

    /// Whether a caller that will keep this bearer should renew it first.
    ///
    /// A 30-minute access token (Plain) handed out with a minute of life left
    /// dies mid-session. Renew once less than 20 minutes remain, or once less
    /// than half the lifetime remains when that is the larger window. Tokens
    /// shorter than that window renew at half their life (at least 60 seconds
    /// early) so a fresh short token is not refreshed the moment it is stored.
    /// Credentials with no expiry are treated as non-expiring.
    pub fn needs_renewal(&self) -> bool {
        self.renewal_lead_ms()
            .zip(self.expires_at_ms)
            .is_some_and(|(lead, exp)| {
                let now = chrono::Utc::now().timestamp_millis();
                exp.saturating_sub(now) <= lead
            })
    }

    fn renewal_lead_ms(&self) -> Option<i64> {
        if self.access_token.is_empty() {
            return None;
        }
        let exp = self.expires_at_ms?;
        let twenty_min = 20 * 60 * 1000;
        let lead = match self.issued_at_ms.filter(|issued| *issued < exp) {
            Some(issued) => {
                let life = exp - issued;
                let half = life / 2;
                let desired = half.max(twenty_min);
                if desired >= life {
                    half.max(60_000).min(life)
                } else {
                    desired
                }
            }
            None => twenty_min,
        };
        Some(lead)
    }

    pub fn access_header(&self) -> String {
        let scheme = canonical_auth_scheme(self.token_type.as_deref().unwrap_or("Bearer"));
        format!("{scheme} {}", self.access_token)
    }

    /// Forget the credential without forgetting *who we are*: the dynamically
    /// registered `client_id` (and endpoints) are reused by the next sign-in,
    /// while an empty access token reads as signed out everywhere.
    pub fn forget_credential(&mut self) {
        self.access_token.clear();
        self.refresh_token = None;
        self.expires_at_ms = None;
    }
}

/// Canonical casing for an HTTP auth scheme. RFC 7235 says schemes are
/// case-insensitive, but real gateways disagree: Notion's MCP endpoint answers
/// `401 invalid_token` to `Authorization: bearer …` and 200 to `Bearer …`, and
/// RFC 6749's own examples hand back `"token_type":"bearer"`. Echoing the
/// server's casing back at it is what broke Notion, so normalise the schemes we
/// know and pass anything exotic through untouched.
pub fn canonical_auth_scheme(raw: &str) -> &str {
    let scheme = raw.trim();
    match known_auth_scheme(scheme) {
        Some(known) => known,
        None if scheme.is_empty() => "Bearer",
        None => scheme,
    }
}

const KNOWN_AUTH_SCHEMES: [&str; 6] = ["Bearer", "DPoP", "Basic", "MAC", "Negotiate", "Digest"];

fn known_auth_scheme(scheme: &str) -> Option<&'static str> {
    KNOWN_AUTH_SCHEMES
        .into_iter()
        .find(|known| scheme.eq_ignore_ascii_case(known))
}

/// `Authorization` value for a user-supplied token, which may or may not
/// already carry a scheme. Shared by the probe, the ACP descriptor and the
/// icon fetch so all three send byte-identical credentials.
pub fn authorization_value(raw: &str) -> String {
    let token = raw.trim();
    match token.split_once(' ') {
        // Only the first word of a *recognised* scheme is a scheme; a token
        // that merely happens to contain a space still gets prefixed.
        Some((scheme, rest)) if !rest.trim().is_empty() => match known_auth_scheme(scheme) {
            Some(known) => format!("{known} {}", rest.trim()),
            None => format!("Bearer {token}"),
        },
        _ => format!("Bearer {token}"),
    }
}

/// Patch sent on upsert — values stay on the device that handles the RPC.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpSecretPatch {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer: Option<String>,
    /// When true, env/headers replace the stored maps. When false (default),
    /// empty patch maps leave existing values; named keys merge/overwrite.
    #[serde(default)]
    pub replace: bool,
}

/// List/detail payload for Settings. Secrets are presence flags only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerView {
    #[serde(flatten)]
    pub server: McpServerPublic,
    #[serde(default)]
    pub status: McpRuntimeStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub has_env: bool,
    #[serde(default)]
    pub has_headers: bool,
    #[serde(default)]
    pub has_bearer: bool,
    #[serde(default)]
    pub oauth: McpOAuthPresence,
    /// The session name agents namespace this server's tools under.
    #[serde(default)]
    pub acp_name: String,
    /// The server's cached mark, inlined so remote viewers render it too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_data: Option<McpIconData>,
    /// Cached per-tool marks (tool name → bytes).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_icon_data: BTreeMap<String, McpIconData>,
}

impl McpServerView {
    pub fn from_parts(server: McpServerPublic, secrets: &McpServerSecrets) -> Self {
        let status = if !server.enabled {
            McpRuntimeStatus::Off
        } else {
            server.last_status.unwrap_or(McpRuntimeStatus::Off)
        };
        let oauth = secrets.oauth_presence(server.kind);
        Self {
            acp_name: server.acp_name(),
            icon_data: None,
            tool_icon_data: BTreeMap::new(),
            tool_count: server.last_tool_count,
            last_error: server.last_error.clone(),
            has_env: secrets.has_env(),
            has_headers: secrets.has_headers(),
            has_bearer: secrets.has_bearer(),
            oauth,
            status: match oauth {
                McpOAuthPresence::SignedOut | McpOAuthPresence::Expired
                    if server.enabled && server.kind == McpConnectionKind::Oauth =>
                {
                    McpRuntimeStatus::NeedsAuth
                }
                _ => status,
            },
            server,
        }
    }
}

/// ACP-ready name: lowercase slug, never colliding with Zeron's own injected `zeron`
/// server.
pub fn acp_server_name(display: &str, id: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in display.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    let slug = if slug.is_empty() {
        let short = id.chars().filter(|c| c.is_ascii_hexdigit()).take(8);
        format!("mcp-{}", short.collect::<String>())
    } else {
        slug
    };
    if slug == "zeron" {
        "user-zeron".into()
    } else {
        slug
    }
}

/// True when `json` (pretty or compact) contains any of the secret strings.
pub fn json_leaks_secret(json: &str, secrets: &[&str]) -> bool {
    secrets
        .iter()
        .any(|secret| !secret.is_empty() && json.contains(secret))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_three_connection_kinds() {
        for kind in McpConnectionKind::ALL {
            let raw = serde_json::to_string(&kind).unwrap();
            let back: McpConnectionKind = serde_json::from_str(&raw).unwrap();
            assert_eq!(back, kind);
        }
        assert_eq!(
            serde_json::from_str::<McpConnectionKind>("\"local\"").unwrap(),
            McpConnectionKind::Local
        );
        assert_eq!(
            serde_json::from_str::<McpConnectionKind>("\"network\"").unwrap(),
            McpConnectionKind::Network
        );
        assert_eq!(
            serde_json::from_str::<McpConnectionKind>("\"oauth\"").unwrap(),
            McpConnectionKind::Oauth
        );
    }

    #[test]
    fn local_requires_command_remote_requires_url() {
        let mut local = McpServerPublic::new("1", "gh", McpConnectionKind::Local);
        assert!(local.validate().is_err());
        local.command = Some("npx".into());
        assert!(local.validate().is_ok());

        let mut net = McpServerPublic::new("2", "lin", McpConnectionKind::Network);
        assert!(net.validate().is_err());
        net.url = Some("javascript:alert(1)".into());
        assert!(net.validate().is_err());
        net.url = Some("https://mcp.example.com/mcp".into());
        assert!(net.validate().is_ok());
    }

    #[test]
    fn oauth_rejects_plain_http_except_loopback() {
        assert!(validate_mcp_url("http://evil.example/mcp", true).is_err());
        assert!(validate_mcp_url("http://127.0.0.1:9/mcp", true).is_ok());
        assert!(validate_mcp_url("https://mcp.example.com", true).is_ok());
    }

    #[test]
    fn public_json_omits_empty_optional_fields() {
        let server = McpServerPublic::new("id-1", "GitHub", McpConnectionKind::Local);
        let raw = serde_json::to_string(&server).unwrap();
        assert!(!raw.contains("command"));
        assert!(!raw.contains("env"));
        assert!(!raw.contains("refresh"));
        assert!(!raw.contains("bearer"));
    }

    #[test]
    fn view_never_copies_secret_values() {
        let mut server = McpServerPublic::new("id-1", "GitHub", McpConnectionKind::Local);
        server.command = Some("npx".into());
        server.env_names = vec!["GITHUB_TOKEN".into()];
        let mut secrets = McpServerSecrets::default();
        secrets
            .env
            .insert("GITHUB_TOKEN".into(), "ghp_super_secret".into());
        let view = McpServerView::from_parts(server, &secrets);
        let json = serde_json::to_string(&view).unwrap();
        assert!(json.contains("GITHUB_TOKEN"));
        assert!(!json.contains("ghp_super_secret"));
        assert!(view.has_env);
    }

    #[test]
    fn acp_name_avoids_zeron_collision() {
        assert_eq!(acp_server_name("GitHub Tools", "abc"), "github-tools");
        assert_eq!(acp_server_name("zeron", "abc"), "user-zeron");
        assert_eq!(acp_server_name("   ", "deadbeef"), "mcp-deadbeef");
    }

    #[test]
    fn only_http_urls_with_a_host_pass() {
        assert!(validate_mcp_url("file:///etc/passwd", false).is_err());
        assert!(validate_mcp_url("https://", false).is_err());
        assert!(validate_mcp_url("HTTPS://mcp.example.com/mcp", false).is_ok());
        assert!(validate_mcp_url("http://[::1]:8080/mcp", true).is_ok());
    }

    #[test]
    fn only_renderable_icon_mimes_are_cached() {
        assert!(mcp_icon_mime_supported("image/png"));
        assert!(mcp_icon_mime_supported("image/svg+xml; charset=utf-8"));
        assert!(!mcp_icon_mime_supported("image/x-icon"));
        assert!(!mcp_icon_mime_supported("text/html"));
        assert_eq!(mcp_icon_extension("image/svg+xml"), "svg");
        assert_eq!(mcp_icon_extension("image/jpeg"), "jpg");
    }

    #[test]
    fn view_carries_the_injected_session_name() {
        let server = McpServerPublic::new("id-1", "GitHub Tools", McpConnectionKind::Local);
        let view = McpServerView::from_parts(server, &McpServerSecrets::default());
        assert_eq!(view.acp_name, "github-tools");
    }

    fn tokens(token_type: Option<&str>) -> McpOAuthTokens {
        McpOAuthTokens {
            access_token: "at_value".into(),
            refresh_token: Some("rt_value".into()),
            // Comfortably live, so presence turns on the credential rather
            // than on the clock.
            expires_at_ms: Some(chrono::Utc::now().timestamp_millis() + 3_600_000),
            issued_at_ms: None,
            token_type: token_type.map(str::to_string),
            client_id: Some("cid".into()),
            client_secret: None,
            token_endpoint: Some("https://mcp.notion.com/token".into()),
            revocation_endpoint: None,
            resource: None,
        }
    }

    #[test]
    fn access_header_capitalises_the_scheme_the_server_handed_back() {
        // Notion's token endpoint answers `"token_type":"bearer"` and its MCP
        // endpoint then 401s on `Authorization: bearer …`.
        assert_eq!(tokens(Some("bearer")).access_header(), "Bearer at_value");
        assert_eq!(tokens(Some("BEARER")).access_header(), "Bearer at_value");
        assert_eq!(tokens(Some("Bearer")).access_header(), "Bearer at_value");
        assert_eq!(tokens(None).access_header(), "Bearer at_value");
        assert_eq!(tokens(Some("dpop")).access_header(), "DPoP at_value");
        // An unrecognised scheme is the server's business, not ours.
        assert_eq!(tokens(Some("Custom")).access_header(), "Custom at_value");
    }

    #[test]
    fn authorization_value_normalises_pasted_tokens() {
        assert_eq!(authorization_value("lin_secret"), "Bearer lin_secret");
        assert_eq!(
            authorization_value("bearer lin_secret"),
            "Bearer lin_secret"
        );
        assert_eq!(
            authorization_value("Bearer lin_secret"),
            "Bearer lin_secret"
        );
        assert_eq!(authorization_value("  lin_secret  "), "Bearer lin_secret");
        // A token that merely contains a space is still a token.
        assert_eq!(authorization_value("weird token"), "Bearer weird token");
    }

    #[test]
    fn forgetting_a_credential_reads_as_signed_out_but_keeps_the_client_id() {
        let mut secrets = McpServerSecrets {
            oauth: Some(tokens(Some("bearer"))),
            ..Default::default()
        };
        assert_eq!(
            secrets.oauth_presence(McpConnectionKind::Oauth),
            McpOAuthPresence::Connected
        );
        secrets.oauth.as_mut().unwrap().forget_credential();
        assert_eq!(
            secrets.oauth_presence(McpConnectionKind::Oauth),
            McpOAuthPresence::SignedOut
        );
        let kept = secrets.oauth.as_ref().unwrap();
        assert_eq!(kept.client_id.as_deref(), Some("cid"));
        assert_eq!(
            kept.token_endpoint.as_deref(),
            Some("https://mcp.notion.com/token")
        );
        assert!(kept.refresh_token.is_none());
    }

    #[test]
    fn a_forgotten_oauth_credential_renders_as_needs_auth() {
        let mut server = McpServerPublic::new("id-1", "Notion", McpConnectionKind::Oauth);
        server.url = Some("https://mcp.notion.com/mcp".into());
        server.last_status = Some(McpRuntimeStatus::NeedsAuth);
        let mut secrets = McpServerSecrets {
            oauth: Some(tokens(Some("bearer"))),
            ..Default::default()
        };
        secrets.oauth.as_mut().unwrap().forget_credential();
        let view = McpServerView::from_parts(server, &secrets);
        assert_eq!(view.status, McpRuntimeStatus::NeedsAuth);
        assert_eq!(view.oauth, McpOAuthPresence::SignedOut);
    }

    #[test]
    fn leak_helper_finds_secrets() {
        assert!(json_leaks_secret(r#"{"x":"tok_abc"}"#, &["tok_abc"]));
        assert!(!json_leaks_secret(r#"{"name":"gh"}"#, &["tok_abc"]));
    }
}
