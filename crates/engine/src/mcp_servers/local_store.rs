//! Local-only MCP server store (0600 atomic JSON persistence) with secret
//! redaction and single-flight local OAuth token refresh.
//!
//! Storage path isolation:
//! - [`WorkspaceScope::Local`] (signed out): `{profile.store_root}/mcp-servers.json`
//!   so the local profile stays completely isolated from synced accounts.
//! - [`WorkspaceScope::Synced`] / [`WorkspaceScope::Development`]:
//!   `{profile.store_root}/mcp-local-servers.json` (stores `Stdio` servers and
//!   any remote servers explicitly marked `local_only: true`): the account's
//!   own, so signing in as someone else never runs agents with its tokens.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use zeron_proto::{
    McpAuthKind, McpServerStatus, McpServerView, McpStorage, McpTransport, WorkspaceScope,
};

use crate::now_ms;
use crate::profile::EngineProfile;
use crate::runner::write_private_atomic;

const STORE_VERSION: u32 = 1;
/// Refresh a local OAuth access token when it has less than 60s remaining.
const OAUTH_REFRESH_LEAD_MS: i64 = 60_000;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Resolve the local store file path for a profile + device data dir.
pub fn store_path_for(profile: &EngineProfile, data_dir: &Path) -> PathBuf {
    let path = match profile.scope() {
        WorkspaceScope::Local => profile.store_root().join("mcp-servers.json"),
        WorkspaceScope::Synced | WorkspaceScope::Development => {
            let path = profile.store_root().join("mcp-local-servers.json");
            // (Builds before 0.3.19 kept one file for every account: the
            // first to sign in here since has it, and no other.)
            let shared = data_dir.join("mcp-local-servers.json");
            if !path.exists() && shared.exists() {
                let _ = std::fs::create_dir_all(profile.store_root());
                if let Err(error) = std::fs::rename(&shared, &path) {
                    tracing::warn!(%error, "mcp: the device's servers weren't moved to this account");
                }
            }
            path
        }
    };
    if !path.exists() {
        migrate_legacy_forge_store(data_dir, &path);
    }
    path
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyServerRecord {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    preset: Option<String>,
    #[serde(default = "default_true")]
    enabled: bool,
    kind: String,
    #[serde(default)]
    transport: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    account_label: Option<String>,
    #[serde(default)]
    last_error: Option<String>,
    #[serde(default)]
    last_status: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacySecretsFile {
    #[serde(default)]
    servers: HashMap<String, LegacyServerSecrets>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyServerSecrets {
    #[serde(default)]
    bearer: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    oauth: Option<LegacyOAuthSecrets>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyOAuthSecrets {
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_at_ms: Option<i64>,
    #[serde(default)]
    token_type: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    token_endpoint: Option<String>,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    resource: Option<String>,
}

fn error_indicates_reauth(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("reauth")
        || lower.contains("re-auth")
        || lower.contains("sign in")
        || lower.contains("invalid_grant")
        || lower.contains("expired")
        || lower.contains("revoked")
        || lower.contains("unauthorized")
        || lower.contains("401")
}

fn map_legacy_server(
    rec: LegacyServerRecord,
    secrets: Option<&LegacyServerSecrets>,
    updated_at: i64,
) -> Option<LocalMcpServer> {
    let id = rec.id.trim().to_owned();
    if id.is_empty() {
        return None;
    }
    let kind = rec.kind.trim().to_ascii_lowercase();
    if !matches!(kind.as_str(), "network" | "oauth" | "stdio" | "local") {
        return None;
    }
    let name = if rec.name.trim().is_empty() {
        id.clone()
    } else {
        rec.name.trim().to_owned()
    };

    let transport = if matches!(kind.as_str(), "stdio" | "local") {
        McpTransport::Stdio
    } else {
        match rec
            .transport
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("stdio") => McpTransport::Stdio,
            Some("sse") => McpTransport::Sse,
            _ => McpTransport::Http,
        }
    };

    let mut env = rec.env;
    if let Some(sec) = secrets {
        for (k, v) in &sec.env {
            env.insert(k.clone(), v.clone());
        }
    }

    let mut merged_headers = rec.headers;
    if let Some(sec) = secrets {
        for (k, v) in &sec.headers {
            merged_headers.insert(k.clone(), v.clone());
        }
    }

    let last_error = rec.last_error.filter(|s| !s.trim().is_empty());

    let (
        auth_kind,
        bearer_token,
        headers,
        oauth,
        oauth_client_id,
        oauth_client_secret,
        oauth_scopes,
        reauth_required,
    ) = if transport == McpTransport::Stdio {
        (
            McpAuthKind::None,
            None,
            BTreeMap::new(),
            None,
            None,
            None,
            Vec::new(),
            false,
        )
    } else if kind == "oauth" {
        let mut oauth_state = None;
        let mut client_id = None;
        let mut client_secret = None;
        let mut scopes = Vec::new();
        if let Some(o) = secrets.and_then(|s| s.oauth.as_ref()) {
            client_id = o.client_id.clone().filter(|s| !s.trim().is_empty());
            client_secret = o.client_secret.clone().filter(|s| !s.is_empty());
            scopes = o.scopes.clone();
            if !o.access_token.trim().is_empty() {
                oauth_state = Some(LocalOAuthState {
                    access_token: o.access_token.clone(),
                    refresh_token: o.refresh_token.clone().filter(|s| !s.is_empty()),
                    token_type: o.token_type.clone().filter(|s| !s.trim().is_empty()),
                    expires_at: o.expires_at_ms,
                    token_endpoint: o.token_endpoint.clone().unwrap_or_default(),
                    client_id: o.client_id.clone().unwrap_or_default(),
                    client_secret: o.client_secret.clone().filter(|s| !s.is_empty()),
                    scopes: o.scopes.clone(),
                    resource: o.resource.clone().filter(|s| !s.is_empty()),
                });
            }
        }
        let reauth = oauth_state.is_none()
            || rec.last_status.as_deref() == Some("needs-auth")
            || last_error.as_deref().is_some_and(error_indicates_reauth);
        (
            McpAuthKind::OAuth,
            None,
            merged_headers,
            oauth_state,
            client_id,
            client_secret,
            scopes,
            reauth,
        )
    } else {
        // kind == "network"
        let bearer = secrets
            .and_then(|s| s.bearer.as_deref())
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned);
        if let Some(tok) = bearer {
            (
                McpAuthKind::Bearer,
                Some(tok),
                merged_headers,
                None,
                None,
                None,
                Vec::new(),
                false,
            )
        } else if !merged_headers.is_empty() {
            (
                McpAuthKind::Headers,
                None,
                merged_headers,
                None,
                None,
                None,
                Vec::new(),
                false,
            )
        } else {
            (
                McpAuthKind::None,
                None,
                BTreeMap::new(),
                None,
                None,
                None,
                Vec::new(),
                false,
            )
        }
    };

    Some(LocalMcpServer {
        id,
        name,
        preset: rec.preset.filter(|s| !s.trim().is_empty()),
        transport,
        url: rec.url.filter(|s| !s.trim().is_empty()),
        command: rec.command.filter(|s| !s.trim().is_empty()),
        args: rec.args,
        env: if transport == McpTransport::Stdio {
            env
        } else {
            BTreeMap::new()
        },
        auth_kind,
        bearer_token,
        headers,
        oauth,
        oauth_client_id,
        oauth_client_secret,
        oauth_scopes,
        enabled: rec.enabled,
        account_label: rec.account_label.filter(|s| !s.trim().is_empty()),
        last_error,
        reauth_required,
        updated_at,
    })
}

/// One-time migration from legacy Forge `{data_dir}/mcp-servers.json` +
/// `{data_dir}/mcp-secrets.json` into `target_path`.
///
/// Runs only when `target_path` does not yet exist and does not collide with
/// `{data_dir}/mcp-servers.json`. Legacy files are left intact as a backup.
fn migrate_legacy_forge_store(data_dir: &Path, target_path: &Path) {
    let legacy_servers_path = data_dir.join("mcp-servers.json");
    if target_path.exists() || legacy_servers_path == target_path {
        return;
    }
    if let (Ok(legacy_parent), Some(Ok(target_parent))) = (
        std::fs::canonicalize(data_dir),
        target_path.parent().map(std::fs::canonicalize),
    ) && legacy_parent == target_parent
        && target_path.file_name().and_then(|n| n.to_str()) == Some("mcp-servers.json")
    {
        return;
    }

    let raw_servers = match std::fs::read(&legacy_servers_path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => {
            tracing::warn!(
                path = %legacy_servers_path.display(),
                error = %err,
                "mcp_servers: failed to read legacy mcp-servers.json"
            );
            return;
        }
    };

    let root: serde_json::Value = match serde_json::from_slice(&raw_servers) {
        Ok(value) => value,
        Err(err) => {
            tracing::warn!(
                path = %legacy_servers_path.display(),
                error = %err,
                "mcp_servers: failed to parse legacy mcp-servers.json"
            );
            return;
        }
    };
    let Some(obj) = root.as_object() else {
        return;
    };
    // Legacy Forge files have no `version` field; `LocalStoreFile` always does.
    if obj.contains_key("version") {
        return;
    }
    let Some(raw_list) = obj.get("servers").and_then(|v| v.as_array()) else {
        return;
    };
    if raw_list.is_empty() {
        return;
    }
    let has_legacy_kind = raw_list.iter().any(|item| {
        item.get("kind")
            .and_then(|k| k.as_str())
            .is_some_and(|k| matches!(k, "network" | "oauth" | "stdio" | "local"))
    });
    if !has_legacy_kind {
        return;
    }

    let legacy_secrets_path = data_dir.join("mcp-secrets.json");
    let secrets_map: HashMap<String, LegacyServerSecrets> =
        match std::fs::read(&legacy_secrets_path) {
            Ok(bytes) => match serde_json::from_slice::<LegacySecretsFile>(&bytes) {
                Ok(file) => file.servers,
                Err(err) => {
                    tracing::warn!(
                        path = %legacy_secrets_path.display(),
                        error = %err,
                        "mcp_servers: failed to parse legacy mcp-secrets.json; migrating server configs without secrets"
                    );
                    HashMap::new()
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
            Err(err) => {
                tracing::warn!(
                    path = %legacy_secrets_path.display(),
                    error = %err,
                    "mcp_servers: failed to read legacy mcp-secrets.json; migrating server configs without secrets"
                );
                HashMap::new()
            }
        };

    let updated_at = now_ms();
    let mut migrated = Vec::with_capacity(raw_list.len());
    for item in raw_list {
        let Ok(rec) = serde_json::from_value::<LegacyServerRecord>(item.clone()) else {
            continue;
        };
        let sec = secrets_map.get(&rec.id);
        if let Some(server) = map_legacy_server(rec, sec, updated_at) {
            migrated.push(server);
        }
    }
    if migrated.is_empty() {
        return;
    }

    let payload = LocalStoreFile {
        version: STORE_VERSION,
        servers: migrated,
    };
    let Ok(mut bytes) = serde_json::to_vec_pretty(&payload) else {
        return;
    };
    bytes.push(b'\n');
    match write_private_atomic(target_path, &bytes) {
        Ok(()) => {
            tracing::info!(
                count = payload.servers.len(),
                target = %target_path.display(),
                "mcp_servers: migrated legacy Forge MCP servers to LocalStore"
            );
        }
        Err(err) => {
            tracing::warn!(
                target = %target_path.display(),
                error = %err,
                "mcp_servers: failed to persist migrated legacy MCP servers"
            );
        }
    }
}

/// Persisted OAuth token bundle for a locally-stored remote MCP server.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalOAuthState {
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_type: Option<String>,
    /// Unix ms timestamp when `access_token` expires.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    pub token_endpoint: String,
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
}

impl std::fmt::Debug for LocalOAuthState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalOAuthState")
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("token_type", &self.token_type)
            .field("expires_at", &self.expires_at)
            .field("token_endpoint", &self.token_endpoint)
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("scopes", &self.scopes)
            .field("resource", &self.resource)
            .finish()
    }
}

/// Full local MCP server record persisted on disk (0600).
#[derive(Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LocalMcpServer {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    pub transport: McpTransport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub auth_kind: McpAuthKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_token: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<LocalOAuthState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_client_secret: Option<String>,
    #[serde(default)]
    pub oauth_scopes: Vec<String>,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub reauth_required: bool,
    pub updated_at: i64,
}

impl Default for LocalMcpServer {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            preset: None,
            transport: McpTransport::Http,
            url: None,
            command: None,
            args: Vec::new(),
            env: BTreeMap::new(),
            auth_kind: McpAuthKind::OAuth,
            bearer_token: None,
            headers: BTreeMap::new(),
            oauth: None,
            oauth_client_id: None,
            oauth_client_secret: None,
            oauth_scopes: Vec::new(),
            enabled: true,
            account_label: None,
            last_error: None,
            reauth_required: false,
            updated_at: 0,
        }
    }
}

impl std::fmt::Debug for LocalMcpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalMcpServer")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("preset", &self.preset)
            .field("transport", &self.transport)
            .field("url", &self.url)
            .field("command", &self.command)
            .field("args", &self.args)
            .field("env_keys", &self.env.keys().collect::<Vec<_>>())
            .field("auth_kind", &self.auth_kind)
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "<redacted>"),
            )
            .field("header_keys", &self.headers.keys().collect::<Vec<_>>())
            .field("oauth", &self.oauth)
            .field("oauth_client_id", &self.oauth_client_id)
            .field(
                "oauth_client_secret",
                &self.oauth_client_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("oauth_scopes", &self.oauth_scopes)
            .field("enabled", &self.enabled)
            .field("account_label", &self.account_label)
            .field("last_error", &self.last_error)
            .field("reauth_required", &self.reauth_required)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

impl LocalMcpServer {
    /// Convert to a redacted [`McpServerView`]. Never exposes `env` values,
    /// `headers` values, bearer tokens, or OAuth credentials.
    pub fn to_view(&self) -> McpServerView {
        let mut env_keys: Vec<String> = self.env.keys().cloned().collect();
        env_keys.sort();

        let mut header_keys: Vec<String> = self.headers.keys().cloned().collect();
        if self.auth_kind == McpAuthKind::Bearer
            && self
                .bearer_token
                .as_deref()
                .is_some_and(|t| !t.trim().is_empty())
            && !header_keys
                .iter()
                .any(|k| k.eq_ignore_ascii_case("authorization"))
        {
            header_keys.push("Authorization".into());
        }
        header_keys.sort();

        let scopes = match &self.oauth {
            Some(oauth) if !oauth.scopes.is_empty() => oauth.scopes.clone(),
            _ => self.oauth_scopes.clone(),
        };

        let status = if !self.enabled {
            McpServerStatus::Disabled
        } else if self.transport == McpTransport::Stdio {
            McpServerStatus::Connected
        } else {
            match self.auth_kind {
                McpAuthKind::None => McpServerStatus::Connected,
                McpAuthKind::Bearer => {
                    if self
                        .bearer_token
                        .as_deref()
                        .is_some_and(|t| !t.trim().is_empty())
                    {
                        McpServerStatus::Connected
                    } else {
                        McpServerStatus::NeedsAuth
                    }
                }
                McpAuthKind::Headers => {
                    if !self.headers.is_empty() {
                        McpServerStatus::Connected
                    } else {
                        McpServerStatus::NeedsAuth
                    }
                }
                McpAuthKind::OAuth => {
                    if self.reauth_required {
                        McpServerStatus::ReauthRequired
                    } else if self
                        .oauth
                        .as_ref()
                        .is_some_and(|o| !o.access_token.is_empty())
                    {
                        McpServerStatus::Connected
                    } else if self.last_error.is_some() {
                        McpServerStatus::Error
                    } else {
                        McpServerStatus::NeedsAuth
                    }
                }
            }
        };

        McpServerView {
            id: self.id.clone(),
            name: self.name.clone(),
            preset: self.preset.clone(),
            transport: self.transport,
            url: self.url.clone(),
            command: self.command.clone(),
            args: self.args.clone(),
            env_keys,
            auth_kind: self.auth_kind,
            header_keys,
            enabled: self.enabled,
            storage: McpStorage::Local,
            status,
            account_label: self.account_label.clone(),
            agent_name: String::new(),
            last_error: self.last_error.clone(),
            scopes,
            updated_at: self.updated_at,
        }
    }
}

/// Resolved upstream URL and auth headers ready for the loopback gateway.
#[derive(Clone)]
pub struct ResolvedLocalUpstream {
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub is_oauth: bool,
}

impl std::fmt::Debug for ResolvedLocalUpstream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedLocalUpstream")
            .field("url", &self.url)
            .field("header_keys", &self.headers.keys().collect::<Vec<_>>())
            .field("is_oauth", &self.is_oauth)
            .finish()
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocalStoreFile {
    version: u32,
    #[serde(default)]
    servers: Vec<LocalMcpServer>,
}

/// Thread-safe local MCP server store backed by a 0600 JSON file.
pub struct LocalStore {
    path: PathBuf,
    servers: Mutex<Vec<LocalMcpServer>>,
    /// Per-server single-flight mutex for local OAuth `refresh_token` grants.
    refresh_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl LocalStore {
    /// Open or initialize the store at `path`.
    pub fn open(path: PathBuf) -> Self {
        let servers = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<LocalStoreFile>(&bytes) {
                Ok(file) => file.servers,
                Err(err) => {
                    tracing::warn!(
                        path = %path.display(),
                        error = %err,
                        "mcp_servers: failed to parse local store; starting empty"
                    );
                    Vec::new()
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "mcp_servers: failed to read local store; starting empty"
                );
                Vec::new()
            }
        };
        Self {
            path,
            servers: Mutex::new(servers),
            refresh_locks: Mutex::new(HashMap::new()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn contains(&self, id: &str) -> bool {
        lock(&self.servers).iter().any(|s| s.id == id)
    }

    pub fn get(&self, id: &str) -> Option<LocalMcpServer> {
        lock(&self.servers).iter().find(|s| s.id == id).cloned()
    }

    pub fn list_raw(&self) -> Vec<LocalMcpServer> {
        lock(&self.servers).clone()
    }

    pub fn list_views(&self) -> Vec<McpServerView> {
        lock(&self.servers)
            .iter()
            .map(LocalMcpServer::to_view)
            .collect()
    }

    /// Insert or replace a server entry and persist atomically at `0600`.
    pub fn upsert(&self, mut server: LocalMcpServer) -> Result<McpServerView, String> {
        server.updated_at = now_ms();
        let mut servers = lock(&self.servers);
        if let Some(existing) = servers.iter_mut().find(|s| s.id == server.id) {
            *existing = server.clone();
        } else {
            servers.push(server.clone());
        }
        self.persist_locked(&servers)?;
        Ok(server.to_view())
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<Option<McpServerView>, String> {
        let mut servers = lock(&self.servers);
        let Some(server) = servers.iter_mut().find(|s| s.id == id) else {
            return Ok(None);
        };
        server.enabled = enabled;
        server.updated_at = now_ms();
        let view = server.to_view();
        self.persist_locked(&servers)?;
        Ok(Some(view))
    }

    pub fn delete(&self, id: &str) -> Result<bool, String> {
        let mut servers = lock(&self.servers);
        let before = servers.len();
        servers.retain(|s| s.id != id);
        if servers.len() == before {
            return Ok(false);
        }
        self.persist_locked(&servers)?;
        Ok(true)
    }

    pub fn set_oauth_tokens(
        &self,
        id: &str,
        oauth: LocalOAuthState,
        account_label: Option<String>,
    ) -> Result<Option<McpServerView>, String> {
        let mut servers = lock(&self.servers);
        let Some(server) = servers.iter_mut().find(|s| s.id == id) else {
            return Ok(None);
        };
        server.oauth_client_id = Some(oauth.client_id.clone());
        if let Some(secret) = &oauth.client_secret {
            server.oauth_client_secret = Some(secret.clone());
        }
        if !oauth.scopes.is_empty() {
            server.oauth_scopes = oauth.scopes.clone();
        }
        server.oauth = Some(oauth);
        if let Some(label) = account_label {
            server.account_label = Some(label);
        }
        server.reauth_required = false;
        server.last_error = None;
        server.updated_at = now_ms();
        let view = server.to_view();
        self.persist_locked(&servers)?;
        Ok(Some(view))
    }

    /// Keep what a refresh of `previous` answered, unless that's no longer
    /// what the server signs in with.
    fn replace_oauth_tokens(&self, id: &str, previous: &str, refreshed: LocalOAuthState) -> Result<bool, String> {
        let mut servers = lock(&self.servers);
        let Some(server) = servers.iter_mut().find(|s| s.id == id) else {
            return Ok(false);
        };
        if server.oauth.as_ref().is_none_or(|now| now.access_token != previous) {
            return Ok(false);
        }
        if !refreshed.scopes.is_empty() {
            server.oauth_scopes = refreshed.scopes.clone();
        }
        server.oauth = Some(refreshed);
        server.reauth_required = false;
        server.last_error = None;
        server.updated_at = now_ms();
        self.persist_locked(&servers)?;
        Ok(true)
    }

    pub fn disconnect_auth(&self, id: &str) -> Result<Option<McpServerView>, String> {
        let mut servers = lock(&self.servers);
        let Some(server) = servers.iter_mut().find(|s| s.id == id) else {
            return Ok(None);
        };
        server.oauth = None;
        server.bearer_token = None;
        server.headers.clear();
        server.reauth_required = false;
        server.last_error = None;
        server.updated_at = now_ms();
        let view = server.to_view();
        self.persist_locked(&servers)?;
        Ok(Some(view))
    }

    fn mark_oauth_error(&self, id: &str, reauth_required: bool, error: String) {
        let mut servers = lock(&self.servers);
        if let Some(server) = servers.iter_mut().find(|s| s.id == id) {
            server.reauth_required = reauth_required;
            server.last_error = Some(error);
            server.updated_at = now_ms();
            let _ = self.persist_locked(&servers);
        }
    }

    fn persist_locked(&self, servers: &[LocalMcpServer]) -> Result<(), String> {
        let payload = LocalStoreFile {
            version: STORE_VERSION,
            servers: servers.to_vec(),
        };
        let mut bytes = serde_json::to_vec_pretty(&payload)
            .map_err(|e| format!("serialize local MCP store: {e}"))?;
        bytes.push(b'\n');
        write_private_atomic(&self.path, &bytes)
            .map_err(|e| format!("persist local MCP store: {e}"))
    }

    fn refresh_lock_for(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = lock(&self.refresh_locks);
        map.entry(id.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Resolve the upstream URL and auth headers for a local remote server,
    /// performing a single-flight OAuth `refresh_token` grant if expiring or
    /// `force_refresh` is requested.
    pub async fn resolve_upstream(
        &self,
        id: &str,
        force_refresh: bool,
        http: &reqwest::Client,
    ) -> Result<ResolvedLocalUpstream, String> {
        let server = self
            .get(id)
            .ok_or_else(|| format!("MCP server '{id}' not found"))?;
        if !server.enabled {
            return Err(format!("MCP server '{id}' is disabled"));
        }
        if server.transport == McpTransport::Stdio {
            return Err(format!("MCP server '{id}' uses stdio, not HTTP"));
        }
        let url = server
            .url
            .clone()
            .filter(|u| !u.trim().is_empty())
            .ok_or_else(|| format!("MCP server '{id}' has no URL"))?;

        match server.auth_kind {
            McpAuthKind::None => Ok(ResolvedLocalUpstream {
                url,
                headers: BTreeMap::new(),
                is_oauth: false,
            }),
            McpAuthKind::Bearer => {
                let token = server
                    .bearer_token
                    .clone()
                    .filter(|t| !t.trim().is_empty())
                    .ok_or_else(|| format!("MCP server '{id}' needs authentication"))?;
                let mut headers = server.headers.clone();
                headers.insert("Authorization".into(), format!("Bearer {token}"));
                Ok(ResolvedLocalUpstream {
                    url,
                    headers,
                    is_oauth: false,
                })
            }
            McpAuthKind::Headers => {
                if server.headers.is_empty() {
                    return Err(format!("MCP server '{id}' has no configured headers"));
                }
                Ok(ResolvedLocalUpstream {
                    url,
                    headers: server.headers.clone(),
                    is_oauth: false,
                })
            }
            McpAuthKind::OAuth => {
                let oauth = server
                    .oauth
                    .clone()
                    .ok_or_else(|| format!("MCP server '{id}' needs OAuth authentication"))?;
                let now = now_ms();
                let expiring = oauth
                    .expires_at
                    .is_some_and(|exp| exp - now <= OAUTH_REFRESH_LEAD_MS);

                if !force_refresh && !expiring {
                    let mut headers = server.headers.clone();
                    headers.insert("Authorization".into(), format_oauth_header(&oauth));
                    return Ok(ResolvedLocalUpstream {
                        url,
                        headers,
                        is_oauth: true,
                    });
                }

                // Single-flight local refresh per server id.
                let previous_token = oauth.access_token.clone();
                let gate = self.refresh_lock_for(id);
                let _guard = gate.lock().await;

                // Re-read after acquiring the gate: a concurrent waiter may
                // have already refreshed the token.
                let current = self
                    .get(id)
                    .ok_or_else(|| format!("MCP server '{id}' not found"))?;
                let current_oauth = current
                    .oauth
                    .clone()
                    .ok_or_else(|| format!("MCP server '{id}' needs OAuth authentication"))?;
                let now = now_ms();
                let current_expiring = current_oauth
                    .expires_at
                    .is_some_and(|exp| exp - now <= OAUTH_REFRESH_LEAD_MS);
                if (!force_refresh && !current_expiring)
                    || (force_refresh && current_oauth.access_token != previous_token)
                {
                    let mut headers = current.headers.clone();
                    headers.insert("Authorization".into(), format_oauth_header(&current_oauth));
                    return Ok(ResolvedLocalUpstream {
                        url,
                        headers,
                        is_oauth: true,
                    });
                }

                let Some(refresh_token) = current_oauth.refresh_token.clone() else {
                    if current_oauth.expires_at.is_some_and(|exp| exp <= now) || force_refresh {
                        self.mark_oauth_error(
                            id,
                            true,
                            "access token expired and no refresh token is stored".into(),
                        );
                        return Err(format!("MCP server '{id}' requires re-authentication"));
                    }
                    let mut headers = current.headers.clone();
                    headers.insert("Authorization".into(), format_oauth_header(&current_oauth));
                    return Ok(ResolvedLocalUpstream {
                        url,
                        headers,
                        is_oauth: true,
                    });
                };

                let refreshed = refresh_local_oauth_token(http, &current_oauth, &refresh_token)
                    .await
                    .map_err(|err| {
                        self.mark_oauth_error(id, err.reauth_required, err.message.clone());
                        err.message
                    })?;

                // Signed out, signed in again or moved while it was asked for:
                // what's there now stands.
                if !self.replace_oauth_tokens(id, &current_oauth.access_token, refreshed.clone())? {
                    return Err(format!("MCP server '{id}' changed while its sign-in was renewed"));
                }
                let mut headers = current.headers.clone();
                headers.insert("Authorization".into(), format_oauth_header(&refreshed));
                Ok(ResolvedLocalUpstream {
                    url,
                    headers,
                    is_oauth: true,
                })
            }
        }
    }
}

fn format_oauth_header(oauth: &LocalOAuthState) -> String {
    let token_type = oauth
        .token_type
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| {
            if t.eq_ignore_ascii_case("bearer") {
                "Bearer"
            } else {
                t
            }
        })
        .unwrap_or("Bearer");
    format!("{token_type} {}", oauth.access_token)
}

struct LocalRefreshError {
    reauth_required: bool,
    message: String,
}

#[derive(Deserialize)]
struct OAuthRefreshResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    token_type: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Deserialize)]
struct OAuthErrorBody {
    #[serde(default)]
    error: String,
    #[serde(default)]
    error_description: String,
}

async fn refresh_local_oauth_token(
    http: &reqwest::Client,
    current: &LocalOAuthState,
    refresh_token: &str,
) -> Result<LocalOAuthState, LocalRefreshError> {
    let mut form: Vec<(&str, String)> = vec![
        ("grant_type", "refresh_token".into()),
        ("refresh_token", refresh_token.to_owned()),
        ("client_id", current.client_id.clone()),
    ];
    if let Some(secret) = current
        .client_secret
        .as_deref()
        .filter(|s| !s.is_empty())
    {
        form.push(("client_secret", secret.to_owned()));
    }
    if let Some(resource) = current.resource.as_deref().filter(|r| !r.is_empty()) {
        form.push(("resource", resource.to_owned()));
    }

    let response = http
        .post(&current.token_endpoint)
        .header("Accept", "application/json")
        .form(&form)
        .send()
        .await
        .map_err(|e| LocalRefreshError {
            reauth_required: false,
            message: format!("OAuth token refresh request failed: {e}"),
        })?;

    let status = response.status();
    let body = response.bytes().await.map_err(|e| LocalRefreshError {
        reauth_required: false,
        message: format!("read OAuth refresh response: {e}"),
    })?;

    if !status.is_success() {
        let parsed = serde_json::from_slice::<OAuthErrorBody>(&body).ok();
        let code = parsed.as_ref().map(|p| p.error.as_str()).unwrap_or("");
        let reauth = matches!(
            code,
            "invalid_grant" | "invalid_client" | "unauthorized_client" | "access_denied"
        ) || status.as_u16() == 400
            || status.as_u16() == 401;
        let detail = parsed
            .map(|p| {
                if !p.error_description.is_empty() {
                    format!("{}: {}", p.error, p.error_description)
                } else if !p.error.is_empty() {
                    p.error
                } else {
                    format!("HTTP {status}")
                }
            })
            .unwrap_or_else(|| format!("HTTP {status}"));
        return Err(LocalRefreshError {
            reauth_required: reauth,
            message: format!("OAuth refresh failed ({detail})"),
        });
    }

    let parsed: OAuthRefreshResponse =
        serde_json::from_slice(&body).map_err(|e| LocalRefreshError {
            reauth_required: false,
            message: format!("parse OAuth refresh response: {e}"),
        })?;
    if parsed.access_token.is_empty() {
        return Err(LocalRefreshError {
            reauth_required: false,
            message: "OAuth refresh returned an empty access_token".into(),
        });
    }

    let expires_at = parsed
        .expires_in
        .filter(|secs| *secs > 0)
        .map(|secs| now_ms() + secs.saturating_mul(1000));
    let scopes = parsed
        .scope
        .map(|s| s.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| current.scopes.clone());

    Ok(LocalOAuthState {
        access_token: parsed.access_token,
        refresh_token: parsed
            .refresh_token
            .filter(|t| !t.is_empty())
            .or_else(|| current.refresh_token.clone()),
        token_type: parsed
            .token_type
            .filter(|t| !t.is_empty())
            .or_else(|| current.token_type.clone()),
        expires_at,
        token_endpoint: current.token_endpoint.clone(),
        client_id: current.client_id.clone(),
        client_secret: current.client_secret.clone(),
        scopes,
        resource: current.resource.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_isolation_between_local_and_synced_profiles() {
        let dir = tempfile::tempdir().unwrap();
        let local_profile = EngineProfile::local(dir.path()).unwrap();
        let synced_profile = EngineProfile::synced(dir.path(), "org-1", "user-1");
        let dev_profile = EngineProfile::development(dir.path(), "dev-org", "dev-user");

        assert_eq!(
            store_path_for(&local_profile, dir.path()),
            local_profile.store_root().join("mcp-servers.json")
        );
        assert_eq!(
            store_path_for(&synced_profile, dir.path()),
            synced_profile.store_root().join("mcp-local-servers.json")
        );
        assert_eq!(
            store_path_for(&dev_profile, dir.path()),
            dev_profile.store_root().join("mcp-local-servers.json")
        );
        assert_ne!(
            store_path_for(&local_profile, dir.path()),
            store_path_for(&synced_profile, dir.path())
        );
    }

    /// A refresh answered after its server signed out changes nothing.
    #[test]
    fn a_refresh_never_undoes_a_sign_out() {
        let dir = tempfile::tempdir().unwrap();
        let store = LocalStore::open(dir.path().join("servers.json"));
        let tokens = |access: &str| LocalOAuthState {
            access_token: access.into(),
            refresh_token: Some("refresh".into()),
            token_type: None,
            expires_at: None,
            token_endpoint: "https://auth.example/token".into(),
            client_id: "client".into(),
            client_secret: None,
            scopes: Vec::new(),
            resource: None,
        };
        store
            .upsert(LocalMcpServer {
                id: "s".into(),
                name: "S".into(),
                auth_kind: McpAuthKind::OAuth,
                oauth: Some(tokens("old")),
                ..Default::default()
            })
            .unwrap();
        assert!(store.replace_oauth_tokens("s", "old", tokens("new")).unwrap());
        assert!(!store.replace_oauth_tokens("s", "old", tokens("stale")).unwrap());
        store.disconnect_auth("s").unwrap();
        assert!(!store.replace_oauth_tokens("s", "new", tokens("late")).unwrap());
        assert!(store.get("s").unwrap().oauth.is_none());
    }

    /// One file once served every account: the first to sign in has it, and
    /// nobody after.
    #[test]
    fn a_shared_store_becomes_the_first_accounts_own() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("mcp-local-servers.json"), "first").unwrap();
        let first = EngineProfile::synced(dir.path(), "org-1", "user-1");
        let second = EngineProfile::synced(dir.path(), "org-1", "user-2");
        let path = store_path_for(&first, dir.path());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "first");
        assert!(!dir.path().join("mcp-local-servers.json").exists());
        assert!(!store_path_for(&second, dir.path()).exists());
        assert_eq!(store_path_for(&first, dir.path()), path);
    }

    #[test]
    fn crud_atomic_0600_and_secret_redaction() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mcp-servers.json");
        let store = LocalStore::open(path.clone());

        let server = LocalMcpServer {
            id: "my-tool".into(),
            name: "My Tool".into(),
            transport: McpTransport::Stdio,
            command: Some("/usr/bin/tool".into()),
            args: vec!["--flag".into()],
            env: [("API_SECRET".into(), "super-secret-env-val".into())].into(),
            auth_kind: McpAuthKind::Headers,
            headers: [("X-Api-Key".into(), "super-secret-header-val".into())].into(),
            bearer_token: Some("super-secret-bearer".into()),
            enabled: true,
            ..Default::default()
        };

        let view = store.upsert(server).unwrap();
        assert_eq!(view.id, "my-tool");
        assert_eq!(view.env_keys, vec!["API_SECRET"]);
        assert_eq!(view.header_keys, vec!["X-Api-Key"]);
        assert_eq!(view.storage, McpStorage::Local);
        assert_eq!(view.status, McpServerStatus::Connected);

        // View JSON must never leak secret values.
        let view_json = serde_json::to_string(&view).unwrap();
        assert!(!view_json.contains("super-secret-env-val"));
        assert!(!view_json.contains("super-secret-header-val"));
        assert!(!view_json.contains("super-secret-bearer"));

        // Permissions on Unix must be 0600.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Disable & reload from disk.
        let disabled = store.set_enabled("my-tool", false).unwrap().unwrap();
        assert_eq!(disabled.status, McpServerStatus::Disabled);

        let reloaded = LocalStore::open(path);
        assert_eq!(reloaded.list_views().len(), 1);
        assert!(!reloaded.list_views()[0].enabled);

        assert!(reloaded.delete("my-tool").unwrap());
        assert!(reloaded.list_views().is_empty());
    }

    #[test]
    fn migrates_legacy_forge_servers_and_secrets_to_local_store() {
        let dir = tempfile::tempdir().unwrap();
        let legacy_servers = serde_json::json!({
            "servers": [
                {
                    "id": "slack-spacexaifte",
                    "name": "Slack - SpaceXAIFTE",
                    "enabled": true,
                    "kind": "network",
                    "transport": "streamable-http",
                    "url": "https://slack-mcp.example.test/mcp"
                },
                {
                    "id": "ora-browser",
                    "name": "Ora Browser",
                    "enabled": true,
                    "kind": "network",
                    "url": "http://127.0.0.1:47100/mcp"
                },
                {
                    "id": "custom-sse",
                    "name": "Custom SSE",
                    "enabled": true,
                    "kind": "network",
                    "transport": "sse",
                    "url": "https://sse.example.test/events",
                    "headers": {
                        "X-Inline": "inline-val",
                        "X-Override": "old-val"
                    }
                },
                {
                    "id": "linear",
                    "name": "Linear",
                    "enabled": true,
                    "kind": "oauth",
                    "transport": "streamable-http",
                    "url": "https://mcp.linear.app/mcp"
                },
                {
                    "id": "plain-reauth",
                    "name": "Plain",
                    "enabled": false,
                    "kind": "oauth",
                    "url": "https://mcp.plain.com/mcp",
                    "lastError": "Token expired, please sign in again"
                },
                {
                    "id": "stdio-tool",
                    "name": "Stdio Tool",
                    "enabled": true,
                    "kind": "stdio",
                    "command": "/usr/local/bin/mcp-tool",
                    "args": ["--serve"],
                    "env": { "BASE": "1", "TOKEN": "placeholder" }
                },
                {
                    "id": "legacy-local-tool",
                    "name": "Legacy Local",
                    "enabled": true,
                    "kind": "local",
                    "command": "/usr/local/bin/legacy-mcp",
                    "args": ["--stdio"]
                }
            ]
        });
        let legacy_secrets = serde_json::json!({
            "servers": {
                "slack-spacexaifte": {
                    "bearer": "synth-slack-bearer-token"
                },
                "custom-sse": {
                    "headers": {
                        "X-Api-Key": "synth-header-secret",
                        "X-Override": "secret-val"
                    }
                },
                "linear": {
                    "oauth": {
                        "accessToken": "synth-linear-access",
                        "refreshToken": "synth-linear-refresh",
                        "expiresAtMs": 1_800_000_000_000i64,
                        "tokenType": "bearer",
                        "clientId": "linear-client-id",
                        "clientSecret": "synth-linear-client-secret",
                        "tokenEndpoint": "https://api.linear.app/oauth/token",
                        "scopes": ["read", "write"],
                        "resource": "https://mcp.linear.app/mcp"
                    }
                },
                "stdio-tool": {
                    "env": {
                        "TOKEN": "synth-stdio-secret",
                        "EXTRA": "2"
                    }
                },
                "legacy-local-tool": {
                    "env": {
                        "LEGACY_KEY": "synth-legacy-env"
                    }
                }
            }
        });
        std::fs::write(
            dir.path().join("mcp-servers.json"),
            serde_json::to_vec_pretty(&legacy_servers).unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("mcp-secrets.json"),
            serde_json::to_vec_pretty(&legacy_secrets).unwrap(),
        )
        .unwrap();

        let profile = EngineProfile::synced(dir.path(), "org-self", "user-self");
        let target = store_path_for(&profile, dir.path());
        assert!(target.exists(), "migrated store should be written");

        // Legacy backup files must remain intact on disk.
        assert!(dir.path().join("mcp-servers.json").exists());
        assert!(dir.path().join("mcp-secrets.json").exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let store = LocalStore::open(target);
        assert_eq!(store.list_raw().len(), 7);

        let slack = store.get("slack-spacexaifte").unwrap();
        assert_eq!(slack.transport, McpTransport::Http);
        assert_eq!(slack.auth_kind, McpAuthKind::Bearer);
        assert_eq!(slack.bearer_token.as_deref(), Some("synth-slack-bearer-token"));
        assert_eq!(slack.to_view().status, McpServerStatus::Connected);

        let ora = store.get("ora-browser").unwrap();
        assert_eq!(ora.transport, McpTransport::Http);
        assert_eq!(ora.auth_kind, McpAuthKind::None);
        assert_eq!(ora.url.as_deref(), Some("http://127.0.0.1:47100/mcp"));
        assert_eq!(ora.to_view().status, McpServerStatus::Connected);

        let sse = store.get("custom-sse").unwrap();
        assert_eq!(sse.transport, McpTransport::Sse);
        assert_eq!(sse.auth_kind, McpAuthKind::Headers);
        assert_eq!(sse.headers.get("X-Inline").map(String::as_str), Some("inline-val"));
        assert_eq!(sse.headers.get("X-Override").map(String::as_str), Some("secret-val"));
        assert_eq!(sse.headers.get("X-Api-Key").map(String::as_str), Some("synth-header-secret"));
        assert_eq!(sse.to_view().status, McpServerStatus::Connected);

        let linear = store.get("linear").unwrap();
        assert_eq!(linear.transport, McpTransport::Http);
        assert_eq!(linear.auth_kind, McpAuthKind::OAuth);
        assert!(!linear.reauth_required);
        assert_eq!(linear.oauth_client_id.as_deref(), Some("linear-client-id"));
        assert_eq!(
            linear.oauth_client_secret.as_deref(),
            Some("synth-linear-client-secret")
        );
        let oauth = linear.oauth.as_ref().expect("linear oauth state");
        assert_eq!(oauth.access_token, "synth-linear-access");
        assert_eq!(oauth.refresh_token.as_deref(), Some("synth-linear-refresh"));
        assert_eq!(oauth.expires_at, Some(1_800_000_000_000));
        assert_eq!(oauth.token_type.as_deref(), Some("bearer"));
        assert_eq!(oauth.token_endpoint, "https://api.linear.app/oauth/token");
        assert_eq!(oauth.client_id, "linear-client-id");
        assert_eq!(
            oauth.client_secret.as_deref(),
            Some("synth-linear-client-secret")
        );
        assert_eq!(oauth.scopes, vec!["read", "write"]);
        assert_eq!(oauth.resource.as_deref(), Some("https://mcp.linear.app/mcp"));
        assert_eq!(format_oauth_header(oauth), "Bearer synth-linear-access");
        assert_eq!(linear.to_view().status, McpServerStatus::Connected);

        let plain = store.get("plain-reauth").unwrap();
        assert!(!plain.enabled);
        assert_eq!(plain.auth_kind, McpAuthKind::OAuth);
        assert!(plain.oauth.is_none());
        assert!(plain.reauth_required);
        assert_eq!(
            plain.last_error.as_deref(),
            Some("Token expired, please sign in again")
        );
        assert_eq!(plain.to_view().status, McpServerStatus::Disabled);

        let stdio = store.get("stdio-tool").unwrap();
        assert_eq!(stdio.transport, McpTransport::Stdio);
        assert_eq!(stdio.auth_kind, McpAuthKind::None);
        assert_eq!(stdio.command.as_deref(), Some("/usr/local/bin/mcp-tool"));
        assert_eq!(stdio.args, vec!["--serve"]);
        assert_eq!(stdio.env.get("BASE").map(String::as_str), Some("1"));
        assert_eq!(
            stdio.env.get("TOKEN").map(String::as_str),
            Some("synth-stdio-secret")
        );
        assert_eq!(stdio.env.get("EXTRA").map(String::as_str), Some("2"));

        let legacy_local = store.get("legacy-local-tool").unwrap();
        assert_eq!(legacy_local.transport, McpTransport::Stdio);
        assert_eq!(legacy_local.auth_kind, McpAuthKind::None);
        assert_eq!(
            legacy_local.env.get("LEGACY_KEY").map(String::as_str),
            Some("synth-legacy-env")
        );

        // Views must never leak any secret values.
        let views_json = serde_json::to_string(&store.list_views()).unwrap();
        for secret in [
            "synth-slack-bearer-token",
            "synth-header-secret",
            "synth-linear-access",
            "synth-linear-refresh",
            "synth-linear-client-secret",
            "synth-stdio-secret",
            "synth-legacy-env",
        ] {
            assert!(!views_json.contains(secret), "view leaked secret {secret}");
        }
    }

    #[test]
    fn legacy_migration_is_idempotent_and_does_not_overwrite_existing_store() {
        let dir = tempfile::tempdir().unwrap();
        let legacy_servers = serde_json::json!({
            "servers": [{
                "id": "legacy-one",
                "name": "Legacy One",
                "enabled": true,
                "kind": "network",
                "url": "http://127.0.0.1:47100/mcp"
            }]
        });
        std::fs::write(
            dir.path().join("mcp-servers.json"),
            serde_json::to_vec_pretty(&legacy_servers).unwrap(),
        )
        .unwrap();

        let profile = EngineProfile::synced(dir.path(), "org-1", "user-1");
        let existing_path = profile.store_root().join("mcp-local-servers.json");
        let existing_store = LocalStore::open(existing_path.clone());
        existing_store
            .upsert(LocalMcpServer {
                id: "already-here".into(),
                name: "Already Here".into(),
                transport: McpTransport::Http,
                url: Some("https://existing.example.test/mcp".into()),
                auth_kind: McpAuthKind::None,
                ..Default::default()
            })
            .unwrap();

        // Calling store_path_for must NOT overwrite existing mcp-local-servers.json.
        let resolved = store_path_for(&profile, dir.path());
        assert_eq!(resolved, existing_path);
        let reloaded = LocalStore::open(resolved);
        assert_eq!(reloaded.list_raw().len(), 1);
        assert!(reloaded.contains("already-here"));
        assert!(!reloaded.contains("legacy-one"));

        // Second profile that has no store yet DOES migrate once, and subsequent
        // edits are not overwritten on reopen.
        let second = EngineProfile::synced(dir.path(), "org-1", "user-2");
        let second_path = store_path_for(&second, dir.path());
        let second_store = LocalStore::open(second_path.clone());
        assert!(second_store.contains("legacy-one"));
        second_store.delete("legacy-one").unwrap();

        let reopened = LocalStore::open(store_path_for(&second, dir.path()));
        assert!(!reopened.contains("legacy-one"));
    }

    #[test]
    fn legacy_migration_degrades_cleanly_with_missing_or_malformed_secrets() {
        // 1. Missing mcp-secrets.json
        let dir_missing = tempfile::tempdir().unwrap();
        let legacy_servers = serde_json::json!({
            "servers": [
                {
                    "id": "oauth-srv",
                    "name": "OAuth Srv",
                    "enabled": true,
                    "kind": "oauth",
                    "url": "https://oauth.example.test/mcp"
                },
                {
                    "id": "net-srv",
                    "name": "Net Srv",
                    "enabled": true,
                    "kind": "network",
                    "url": "http://127.0.0.1:47100/mcp"
                }
            ]
        });
        std::fs::write(
            dir_missing.path().join("mcp-servers.json"),
            serde_json::to_vec_pretty(&legacy_servers).unwrap(),
        )
        .unwrap();

        let profile = EngineProfile::local(dir_missing.path()).unwrap();
        let store = LocalStore::open(store_path_for(&profile, dir_missing.path()));
        assert_eq!(store.list_raw().len(), 2);
        let oauth = store.get("oauth-srv").unwrap();
        assert_eq!(oauth.auth_kind, McpAuthKind::OAuth);
        assert!(oauth.oauth.is_none());
        assert!(oauth.reauth_required);
        assert_eq!(oauth.to_view().status, McpServerStatus::ReauthRequired);
        let net = store.get("net-srv").unwrap();
        assert_eq!(net.auth_kind, McpAuthKind::None);
        assert_eq!(net.to_view().status, McpServerStatus::Connected);

        // 2. Malformed mcp-secrets.json
        let dir_corrupt = tempfile::tempdir().unwrap();
        std::fs::write(
            dir_corrupt.path().join("mcp-servers.json"),
            serde_json::to_vec_pretty(&legacy_servers).unwrap(),
        )
        .unwrap();
        std::fs::write(dir_corrupt.path().join("mcp-secrets.json"), "{not valid json").unwrap();

        let profile2 = EngineProfile::synced(dir_corrupt.path(), "org-1", "user-1");
        let store2 = LocalStore::open(store_path_for(&profile2, dir_corrupt.path()));
        assert_eq!(store2.list_raw().len(), 2);
        assert!(store2.get("oauth-srv").unwrap().reauth_required);
        assert_eq!(store2.get("net-srv").unwrap().auth_kind, McpAuthKind::None);
    }

    #[test]
    fn legacy_migration_skips_versioned_store_and_same_path_collision() {
        let dir = tempfile::tempdir().unwrap();
        // A file with a `version` field is already LocalStoreFile, not legacy Forge.
        let versioned = serde_json::json!({
            "version": 1,
            "servers": [{
                "id": "v1-srv",
                "name": "V1",
                "kind": "network",
                "url": "https://example.test/mcp"
            }]
        });
        std::fs::write(
            dir.path().join("mcp-servers.json"),
            serde_json::to_vec_pretty(&versioned).unwrap(),
        )
        .unwrap();
        let profile = EngineProfile::synced(dir.path(), "org-1", "user-1");
        let target = store_path_for(&profile, dir.path());
        assert!(!target.exists());

        // Same-path collision guard: target == {data_dir}/mcp-servers.json
        let dir2 = tempfile::tempdir().unwrap();
        let raw_legacy = r#"{"servers":[{"id":"a","name":"A","kind":"network","url":"http://127.0.0.1:47100/mcp"}]}"#;
        let same_path = dir2.path().join("mcp-servers.json");
        std::fs::write(&same_path, raw_legacy).unwrap();
        migrate_legacy_forge_store(dir2.path(), &same_path);
        assert_eq!(std::fs::read_to_string(&same_path).unwrap(), raw_legacy);
    }
}
