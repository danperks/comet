//! Device-local MCP server registry (Settings → MCP).
//!
//! Public descriptors live in `{data_dir}/mcp-servers.json`. Tokens, bearer
//! values, and env/header values live in `{data_dir}/mcp-secrets.json` (0600).
//! Neither file is the workspace CRDT — workspace JSON must never grow secrets.
//!
//! A run on an ACP harness is handed the enabled servers, plus the ones its
//! folder declares in `.cursor/mcp.json`, `.mcp.json` or `.codex/config.toml`
//! ([`scope_run`]). Claude Code, Codex, Cursor and opencode read the user's
//! own MCP config natively and get nothing from here. `EngineRpc::handle`
//! routes every method [`handles`] claims to [`handle_rpc`].

pub mod icons;
pub mod oauth;
pub mod proxy;
mod rpc;
mod slack_unfurl;

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::watch;

use zeron_harness::mcp_client::{
    McpIconSource, McpProbeError, McpProbeResult, acp_descriptor, probe_server,
    tag_descriptors_with_chat,
};
use zeron_proto::HarnessId;
use zeron_proto::mcp::{
    McpConnectionKind, McpHttpTransport, McpIcon, McpOAuthPoll, McpOAuthPollStatus, McpOAuthStart,
    McpRuntimeStatus, McpSecretPatch, McpServerPublic, McpServerSecrets, McpServerView,
    authorization_value, json_leaks_secret,
};

use self::icons::IconCache;
use self::oauth::{
    McpOAuthPending, OAuthLoopback, authorization_url, discover, maybe_register, pkce_pair,
    post_form, post_form_detailed, refresh_body, token_exchange_body,
};
use crate::{new_id, now_ms};

pub use proxy::McpProxyEndpoint;
pub use rpc::{forwardable, handle_rpc, handles};

const SERVERS_FILE: &str = "mcp-servers.json";
const SECRETS_FILE: &str = "mcp-secrets.json";

/// Row subtitle for an OAuth server that has never been signed in.
const NOT_SIGNED_IN: &str = "Not signed in — choose Sign in to connect.";

/// Scopes to ask for when the server advertises none of its own.
const FALLBACK_SCOPE: &str = "openid profile email offline_access";

/// Why a refresh did not produce a token. The distinction decides whether the
/// stored credential survives: an authorization server that rejected the grant
/// has retired it, while one we could not reach has said nothing at all, and
/// discarding a good refresh token over a flaky network sends the user back
/// through the browser for no reason.
#[derive(Debug, Clone)]
enum RefreshError {
    Rejected(String),
    Unavailable(String),
}

impl std::fmt::Display for RefreshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected(msg) | Self::Unavailable(msg) => f.write_str(msg),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServersFile {
    #[serde(default)]
    servers: Vec<McpServerPublic>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SecretsFile {
    #[serde(default)]
    servers: BTreeMap<String, McpServerSecrets>,
}

struct Inner {
    servers_path: PathBuf,
    secrets_path: PathBuf,
    icons: IconCache,
    servers: Mutex<Vec<McpServerPublic>>,
    secrets: Mutex<BTreeMap<String, McpServerSecrets>>,
    pending: AsyncMutex<BTreeMap<String, McpOAuthPending>>,
    polls: Mutex<BTreeMap<String, McpOAuthPoll>>,
    /// Per-server probe gate: `true` while a handshake is in flight. A second
    /// caller waits on the watch instead of paying for its own handshake, so a
    /// sign-in that both the engine and a client react to costs one probe.
    probes: Mutex<BTreeMap<String, watch::Sender<bool>>>,
    /// Per-server refresh gate. OAuth 2.1 has authorization servers rotate a
    /// public client's refresh token on every use, so two refreshes racing
    /// would spend the same token twice and the loser's `invalid_grant` would
    /// evict a credential that had just been renewed.
    refresh_locks: Mutex<BTreeMap<String, Arc<AsyncMutex<()>>>>,
    loopback: OAuthLoopback,
    /// See [`McpStore::generation`].
    generation: AtomicU64,
    /// Last health check per server id: when, and whether it answered. A
    /// server that failed one is left off runs until it is checked again.
    health: Mutex<HashMap<String, (std::time::Instant, bool)>>,
    /// Ids with a health check in flight.
    health_checks: Mutex<std::collections::HashSet<String>>,
    /// Next time a failed refresh may be retried, and how many failures are
    /// in the current streak. A rejected grant is not recorded here: that
    /// credential is forgotten and the row goes to needs-auth.
    oauth_backoff: Mutex<HashMap<String, (std::time::Instant, u32)>>,
    renewal_started: AtomicBool,
}

/// How often the background renewal pass wakes. Each pass only talks to a
/// token endpoint whose stored credential is inside the renewal window.
const RENEWAL_INTERVAL: Duration = Duration::from_secs(30);

/// How long a health check stands. A dead server (unreachable, signed out,
/// or too slow to list its tools) cost every new agent session its connect
/// timeout, so it stays off runs until a check after this finds it back.
const HEALTH_TTL: Duration = Duration::from_secs(10 * 60);

#[derive(Clone)]
pub struct McpStore {
    inner: Arc<Inner>,
}

impl McpStore {
    pub fn load(data_dir: &Path) -> Self {
        let servers_path = data_dir.join(SERVERS_FILE);
        let secrets_path = data_dir.join(SECRETS_FILE);
        let servers = std::fs::read_to_string(&servers_path)
            .ok()
            .and_then(|text| serde_json::from_str::<ServersFile>(&text).ok())
            .unwrap_or_default()
            .servers;
        let secrets = std::fs::read_to_string(&secrets_path)
            .ok()
            .and_then(|text| serde_json::from_str::<SecretsFile>(&text).ok())
            .unwrap_or_default()
            .servers;
        Self {
            inner: Arc::new(Inner {
                servers_path,
                secrets_path,
                icons: IconCache::new(data_dir),
                servers: Mutex::new(servers),
                secrets: Mutex::new(secrets),
                pending: AsyncMutex::new(BTreeMap::new()),
                polls: Mutex::new(BTreeMap::new()),
                probes: Mutex::new(BTreeMap::new()),
                refresh_locks: Mutex::new(BTreeMap::new()),
                loopback: OAuthLoopback::new(),
                generation: AtomicU64::new(0),
                health: Mutex::new(HashMap::new()),
                health_checks: Mutex::new(std::collections::HashSet::new()),
                oauth_backoff: Mutex::new(HashMap::new()),
                renewal_started: AtomicBool::new(false),
            }),
        }
    }

    pub fn empty_for_tests(dir: &Path) -> Self {
        Self::load(dir)
    }

    /// Moves whenever what a run would be handed may have changed: an edit,
    /// a toggle, a delete, a sign-in or sign-out, a token refresh, or a probe
    /// that reached the server. An ACP agent reads `mcpServers` only at
    /// `session/new`/`session/load`, and drops for good a server that fails
    /// there; a run records the generation its session was established under,
    /// and one that falls behind is replaced on its next prompt
    /// ([`session_stale`]) rather than handed it.
    pub fn generation(&self) -> u64 {
        self.inner.generation.load(Ordering::Acquire)
    }

    fn bump_generation(&self) {
        self.inner.generation.fetch_add(1, Ordering::Release);
        // An edit, toggle, sign-in or refresh may have revived a server.
        self.inner
            .health
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    /// Whether the last health check (if still current) found `id` dead.
    fn known_dead(&self, id: &str) -> bool {
        self.inner
            .health
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .is_some_and(|(at, alive)| !alive && at.elapsed() < HEALTH_TTL)
    }

    /// Check, in the background, every enabled server whose health is unknown
    /// or stale. Never blocks a run: an unknown server is attached until a
    /// check finds it dead.
    pub fn refresh_health(&self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let due: Vec<(McpServerPublic, McpServerSecrets)> = {
            let health = self.inner.health.lock().unwrap_or_else(PoisonError::into_inner);
            let mut checks = self
                .inner
                .health_checks
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let secrets = self.secrets().clone();
            self.servers()
                .iter()
                .filter(|server| server.enabled)
                .filter(|server| {
                    health
                        .get(&server.id)
                        .is_none_or(|(at, _)| at.elapsed() >= HEALTH_TTL)
                })
                .filter(|server| checks.insert(server.id.clone()))
                .map(|server| {
                    let secret = secrets.get(&server.id).cloned().unwrap_or_default();
                    (server.clone(), secret)
                })
                .collect()
        };
        for (server, secret) in due {
            let store = self.clone();
            runtime.spawn(async move {
                let alive = match probe_server(&server, &secret).await {
                    Ok(_) => true,
                    Err(err) => {
                        tracing::info!(id = %server.id, name = %server.name, error = %err,
                            "MCP server failed its health check; leaving it off new runs");
                        false
                    }
                };
                store
                    .inner
                    .health
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(server.id.clone(), (std::time::Instant::now(), alive));
                store
                    .inner
                    .health_checks
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&server.id);
            });
        }
    }

    fn servers(&self) -> MutexGuard<'_, Vec<McpServerPublic>> {
        self.inner
            .servers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn secrets(&self) -> MutexGuard<'_, BTreeMap<String, McpServerSecrets>> {
        self.inner
            .secrets
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn list(&self) -> Vec<McpServerView> {
        let servers = self.servers().clone();
        let secrets = self.secrets().clone();
        servers
            .into_iter()
            .map(|server| {
                let secret = secrets.get(&server.id).cloned().unwrap_or_default();
                let icon_data = server.icon.as_ref().and_then(|i| self.inner.icons.data(i));
                let tool_icon_data = server
                    .tool_icons
                    .iter()
                    .filter_map(|(tool, icon)| Some((tool.clone(), self.inner.icons.data(icon)?)))
                    .collect();
                let mut view = McpServerView::from_parts(server, &secret);
                view.icon_data = icon_data;
                view.tool_icon_data = tool_icon_data;
                view
            })
            .collect()
    }

    /// Resolve, fetch and cache the icons a probe advertised (falling back to
    /// the origin's favicon for remote servers that ship none), then stamp
    /// the server as checked.
    async fn record_icons(
        &self,
        id: &str,
        probe: Option<&McpProbeResult>,
        secrets: &McpServerSecrets,
    ) {
        let Some((server, _)) = self.get(id) else {
            return;
        };
        let mut next = server.clone();
        if let Some(probe) = probe {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .ok();
            if let Some(client) = client {
                next.icon = self
                    .resolve_server_icon(&client, &server, secrets, probe)
                    .await
                    .or(server.icon.clone());
                next.tool_icons = self
                    .resolve_tool_icons(&client, &server, secrets, probe)
                    .await;
            }
        }
        next.icons_checked_at_ms = Some(now_ms());
        self.replace_server(next);
        self.prune_icons();
        let _ = self.persist();
    }

    async fn resolve_server_icon(
        &self,
        client: &reqwest::Client,
        server: &McpServerPublic,
        secrets: &McpServerSecrets,
        probe: &McpProbeResult,
    ) -> Option<McpIcon> {
        let advertised = icons::pick_icon(&probe.server_icons)
            .and_then(|icon| icons::resolve_src(&icon.src, server.url.as_deref()));
        let mut candidates: Vec<String> = advertised.into_iter().collect();
        if candidates.is_empty() {
            candidates =
                icons::favicon_candidates(server.url.as_deref(), probe.website_url.as_deref());
        }
        for src in candidates {
            // An unchanged mark needs no round trip.
            if let Some(existing) = server.icon.as_ref().filter(|i| i.src == src)
                && self.inner.icons.data(existing).is_some()
            {
                return Some(existing.clone());
            }
            let headers = icon_headers(&src, server, secrets);
            if let Some((mime, bytes)) = icons::fetch_icon(client, &src, &headers).await
                && let Some(icon) = self.inner.icons.store(&src, &mime, &bytes)
            {
                return Some(icon);
            }
        }
        for src in icons::discover_base_domain_favicons(client, server.url.as_deref()).await {
            // Domain discovery is deliberately unauthenticated. It may resolve
            // to a CDN and server credentials must never follow it.
            if let Some(existing) = server.icon.as_ref().filter(|i| i.src == src)
                && self.inner.icons.data(existing).is_some()
            {
                return Some(existing.clone());
            }
            if let Some((mime, bytes)) = icons::fetch_icon(client, &src, &[]).await
                && let Some(icon) = self.inner.icons.store(&src, &mime, &bytes)
            {
                return Some(icon);
            }
        }
        for src in icons::base_domain_favicon_candidates(server.url.as_deref()) {
            if let Some(existing) = server.icon.as_ref().filter(|i| i.src == src)
                && self.inner.icons.data(existing).is_some()
            {
                return Some(existing.clone());
            }
            if let Some((mime, bytes)) = icons::fetch_icon(client, &src, &[]).await
                && let Some(icon) = self.inner.icons.store(&src, &mime, &bytes)
            {
                return Some(icon);
            }
        }
        None
    }

    async fn resolve_tool_icons(
        &self,
        client: &reqwest::Client,
        server: &McpServerPublic,
        secrets: &McpServerSecrets,
        probe: &McpProbeResult,
    ) -> BTreeMap<String, McpIcon> {
        /// Cap the per-tool marks one server can park on this device.
        const MAX_TOOL_ICONS: usize = 32;
        let mut out = BTreeMap::new();
        for (tool, icons) in probe.tool_icons.iter().take(MAX_TOOL_ICONS) {
            let Some(src) = pick_tool_icon_src(icons, server) else {
                continue;
            };
            if let Some(existing) = server.tool_icons.get(tool).filter(|i| i.src == src)
                && self.inner.icons.data(existing).is_some()
            {
                out.insert(tool.clone(), existing.clone());
                continue;
            }
            let headers = icon_headers(&src, server, secrets);
            if let Some((mime, bytes)) = icons::fetch_icon(client, &src, &headers).await
                && let Some(icon) = self.inner.icons.store(&src, &mime, &bytes)
            {
                out.insert(tool.clone(), icon);
            }
        }
        out
    }

    /// Delete cached blobs nothing references any more.
    fn prune_icons(&self) {
        let keep: Vec<String> = self
            .servers()
            .iter()
            .flat_map(|s| {
                s.icon
                    .iter()
                    .chain(s.tool_icons.values())
                    .map(|i| i.file.clone())
                    .collect::<Vec<_>>()
            })
            .collect();
        self.inner.icons.prune(&keep);
    }

    /// One server's published view, marks included.
    pub fn view(&self, id: &str) -> Option<McpServerView> {
        self.list().into_iter().find(|v| v.server.id == id)
    }

    pub fn get(&self, id: &str) -> Option<(McpServerPublic, McpServerSecrets)> {
        let server = self.servers().iter().find(|s| s.id == id).cloned()?;
        let secret = self.secrets().get(id).cloned().unwrap_or_default();
        Some((server, secret))
    }

    /// Load this device's store and make it the one [`scope_run`] reads.
    pub fn open(data_dir: &Path, device_id: &str) -> Self {
        let store = Self::load(data_dir);
        store.register(device_id);
        store
    }

    /// Make this store the one [`scope_run`] reads for `device_id`.
    pub fn register(&self, device_id: &str) {
        registry()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(device_id.to_owned(), self.clone());
        self.refresh_health();
        self.spawn_oauth_renewal();
    }

    /// Refresh enabled OAuth credentials before they expire, for as long as
    /// this store is registered. A run still renews at start; this covers the
    /// gap where a harness keeps the bearer it was handed.
    fn spawn_oauth_renewal(&self) {
        if self
            .inner
            .renewal_started
            .swap(true, Ordering::AcqRel)
        {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            self.inner.renewal_started.store(false, Ordering::Release);
            return;
        };
        let store = self.clone();
        runtime.spawn(async move {
            loop {
                tokio::time::sleep(RENEWAL_INTERVAL).await;
                store.refresh_expiring_oauth().await;
            }
        });
    }

    /// The ACP descriptors for one chat's run: the enabled servers, then the
    /// run folder's project config (Settings wins a name collision). Network
    /// servers are tagged with the chat (`X-Agent-Client`) so a server can keep
    /// per-chat state even though the agent opens a fresh MCP session a turn.
    ///
    /// With `proxy`, OAuth and Authorization-only servers point at the
    /// engine's local proxy ([`proxy`]) and carry no upstream secret.
    pub async fn run_servers(
        &self,
        run_cwd: &str,
        chat_id: &str,
        proxy: Option<&McpProxyEndpoint>,
    ) -> Vec<serde_json::Value> {
        // Without the proxy the descriptors carry a bearer the agent reuses
        // for the whole run, so anything close to expiry is renewed first.
        self.refresh_expiring_oauth().await;
        self.refresh_health();
        let mut servers = self.acp_servers(proxy);
        let taken: std::collections::HashSet<String> = servers
            .iter()
            .filter_map(|s| s.get("name").and_then(|n| n.as_str()).map(str::to_string))
            .collect();
        for server in project_acp_servers(Path::new(run_cwd)) {
            let name = server.get("name").and_then(|n| n.as_str()).unwrap_or("");
            if !name.is_empty() && !taken.contains(name) {
                servers.push(server);
            }
        }
        tag_descriptors_with_chat(servers, chat_id)
    }

    /// Enabled ACP descriptors with secrets injected (live session handshake).
    pub fn enabled_acp_servers(&self) -> Vec<serde_json::Value> {
        self.acp_servers(None)
    }

    fn acp_servers(&self, proxy: Option<&McpProxyEndpoint>) -> Vec<serde_json::Value> {
        let servers = self.servers().clone();
        let secrets = self.secrets().clone();
        servers
            .iter()
            .filter(|s| s.enabled)
            .filter(|s| !self.known_dead(&s.id))
            .filter_map(|server| {
                let secret = secrets.get(&server.id).cloned().unwrap_or_default();
                let desc = match proxy {
                    Some(proxy) if proxy::proxied(server, &secret) => {
                        proxy::descriptor(proxy, server)
                    }
                    _ => acp_descriptor(server, &secret),
                };
                match desc {
                    Ok(desc) => Some(desc),
                    Err(err) => {
                        tracing::warn!(id = %server.id, error = %err, "skipping MCP server");
                        None
                    }
                }
            })
            .collect()
    }

    pub fn upsert(
        &self,
        mut server: McpServerPublic,
        patch: McpSecretPatch,
    ) -> Result<McpServerView, String> {
        if server.id.trim().is_empty() {
            server.id = new_id();
        }
        server.name = server.name.trim().to_string();
        if let Some(command) = server.command.as_mut() {
            *command = command.trim().to_string();
        }
        if let Some(cwd) = server.cwd.as_mut() {
            *cwd = cwd.trim().to_string();
            if cwd.is_empty() {
                server.cwd = None;
            }
        }
        if let Some(url) = server.url.as_mut() {
            *url = url.trim().to_string();
        }
        server.validate()?;
        {
            let mut secrets = self.secrets();
            let slot = secrets.entry(server.id.clone()).or_default();
            apply_secret_patch(slot, &mut server, patch);
            if slot.is_empty() {
                secrets.remove(&server.id);
            }
        }
        server.env_names.sort();
        server.env_names.dedup();
        server.header_names.sort();
        server.header_names.dedup();
        {
            let mut list = self.servers();
            if let Some(existing) = list.iter_mut().find(|s| s.id == server.id) {
                // The editor sends a fresh descriptor: carry the cached marks
                // across an edit, but drop them when the server it points at
                // changed (they belonged to the old endpoint).
                let same_endpoint = existing.url == server.url
                    && existing.command == server.command
                    && existing.args == server.args;
                if same_endpoint {
                    server.icon = existing.icon.clone();
                    server.tool_icons = existing.tool_icons.clone();
                    server.icons_checked_at_ms = existing.icons_checked_at_ms;
                }
                *existing = server.clone();
            } else {
                list.push(server.clone());
            }
        }
        self.bump_generation();
        self.prune_icons();
        self.persist()?;
        let secret = self.secrets().get(&server.id).cloned().unwrap_or_default();
        Ok(self
            .list()
            .into_iter()
            .find(|v| v.server.id == server.id)
            .unwrap_or_else(|| McpServerView::from_parts(server, &secret)))
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        self.servers().retain(|s| s.id != id);
        self.secrets().remove(id);
        self.inner
            .polls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
        self.inner
            .probes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
        self.bump_generation();
        self.prune_icons();
        self.persist()
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<McpServerView, String> {
        {
            let mut list = self.servers();
            let server = list
                .iter_mut()
                .find(|s| s.id == id)
                .ok_or_else(|| format!("unknown MCP server {id}"))?;
            server.enabled = enabled;
            if !enabled {
                server.last_status = Some(McpRuntimeStatus::Off);
            }
        }
        self.bump_generation();
        self.persist()?;
        self.get(id)
            .map(|(s, sec)| McpServerView::from_parts(s, &sec))
            .ok_or_else(|| format!("unknown MCP server {id}"))
    }

    /// Probe a server and record the outcome.
    ///
    /// An OAuth server that answers 401 is not an *error* — it is a server
    /// asking to be signed in again. Those come back as `Ok` with a
    /// [`McpRuntimeStatus::NeedsAuth`] view so the row can offer re-auth,
    /// instead of an `Err` the settings page would raise as a banner carrying
    /// the upstream's raw JSON. Transport failures still return `Err`.
    ///
    /// Coalesced: when a probe for this server is already in flight — the
    /// post-sign-in one, or another viewer's Refresh — this waits for that
    /// probe and reports its result instead of handshaking again.
    pub async fn test(&self, id: &str) -> Result<McpServerView, String> {
        match self.claim_probe(id) {
            Ok(guard) => {
                let outcome = self.probe_and_record(id).await;
                drop(guard);
                outcome
            }
            Err(rx) => {
                await_probe(rx).await;
                // The recorded view, so a joiner reports the same status, tool
                // count and mark the probe's owner did. A probe that failed
                // reaches the joiner as a row carrying the error rather than
                // as an `Err` — the same honest surfacing an owner gets for a
                // 401, and Refresh is still there to retry.
                self.view(id)
                    .ok_or_else(|| format!("unknown MCP server {id}"))
            }
        }
    }

    async fn probe_and_record(&self, id: &str) -> Result<McpServerView, String> {
        let (server, mut secrets) = self
            .get(id)
            .ok_or_else(|| format!("unknown MCP server {id}"))?;
        self.record_status(&server.id, McpRuntimeStatus::Connecting, None, None);
        let oauth = server.kind == McpConnectionKind::Oauth;
        if oauth {
            if secrets.oauth.is_none() {
                return Ok(self.record_needs_auth(&server, NOT_SIGNED_IN.into()));
            }
            // A token at (or near) its expiry is refreshed before we spend a
            // round trip discovering it is stale.
            match self.refresh_if_needed(&server.id, false).await {
                Ok(()) => {}
                Err(RefreshError::Rejected(err)) => {
                    tracing::debug!(id = %server.id, error = %err, "mcp: pre-probe refresh rejected");
                    return Ok(self.reauth_required(&server));
                }
                Err(RefreshError::Unavailable(err)) => {
                    tracing::debug!(id = %server.id, error = %err, "mcp: pre-probe refresh unreachable");
                    return Err(self.record_failure(&server, err));
                }
            }
            secrets = self.get(id).map(|(_, s)| s).unwrap_or(secrets);
        }
        match probe_server(&server, &secrets).await {
            Ok(probe) => self.record_probe(&server, &secrets, probe).await,
            Err(McpProbeError::NeedsAuth(_)) if oauth => {
                // 401 with a token we believed was live: spend the refresh
                // token and retry exactly once before asking the user.
                tracing::debug!(id = %server.id, "mcp: probe rejected our token, refreshing");
                match self.refresh_if_needed(&server.id, true).await {
                    Ok(()) => {}
                    Err(RefreshError::Rejected(_)) => return Ok(self.reauth_required(&server)),
                    Err(RefreshError::Unavailable(err)) => {
                        return Err(self.record_failure(&server, err));
                    }
                }
                let secrets = self.get(id).map(|(_, s)| s).unwrap_or(secrets);
                match probe_server(&server, &secrets).await {
                    Ok(probe) => self.record_probe(&server, &secrets, probe).await,
                    Err(McpProbeError::NeedsAuth(_)) => Ok(self.reauth_required(&server)),
                    // A refreshed token that hits a transport failure is a
                    // server problem, not a sign-in problem — keep the token.
                    Err(McpProbeError::Failed(err)) => Err(self.record_failure(&server, err)),
                }
            }
            Err(McpProbeError::NeedsAuth(err)) => {
                self.record_status(
                    &server.id,
                    McpRuntimeStatus::NeedsAuth,
                    None,
                    Some(err.clone()),
                );
                let _ = self.persist();
                Err(err)
            }
            Err(McpProbeError::Failed(err)) => Err(self.record_failure(&server, err)),
        }
    }

    /// Fold a successful handshake into the stored status, tool count and marks.
    async fn record_probe(
        &self,
        server: &McpServerPublic,
        secrets: &McpServerSecrets,
        probe: McpProbeResult,
    ) -> Result<McpServerView, String> {
        let mut next = server.clone();
        next.last_status = Some(McpRuntimeStatus::Connected);
        next.last_tool_count = Some(probe.tool_count);
        next.last_tool_names = probe.tool_names.clone();
        next.last_error = None;
        self.replace_server(next.clone());
        // A server that was down when a session loaded is missing from that
        // session for good; reaching it now is a reason to reload.
        self.bump_generation();
        self.persist()?;
        // The handshake we just paid for is also the cheapest moment to learn
        // the server's mark.
        self.record_icons(&server.id, Some(&probe), secrets).await;
        Ok(self
            .view(&server.id)
            .unwrap_or_else(|| McpServerView::from_parts(next, secrets)))
    }

    fn record_failure(&self, server: &McpServerPublic, err: String) -> String {
        self.record_status(&server.id, McpRuntimeStatus::Error, None, Some(err.clone()));
        let _ = self.persist();
        err
    }

    /// The stored credential is dead: forget it (keeping the registered
    /// client) so the row flips to "Sign in" with a reason a human can act on,
    /// rather than repeating the upstream's 401 body forever.
    fn reauth_required(&self, server: &McpServerPublic) -> McpServerView {
        {
            let mut secrets = self.secrets();
            if let Some(slot) = secrets.get_mut(&server.id)
                && let Some(tokens) = slot.oauth.as_mut()
            {
                tokens.forget_credential();
            }
        }
        let message = format!(
            "{} rejected the saved sign-in — sign in again.",
            server.name
        );
        self.record_needs_auth(server, message)
    }

    /// [`Self::reauth_required`], unless the credential that produced
    /// `rejected` is already gone: requests that were in flight together all
    /// see the same rejection, and only the first flips the row.
    fn reauth_required_once(&self, id: &str, rejected: &str) {
        let forgot = {
            let mut secrets = self.secrets();
            match secrets.get_mut(id).and_then(|slot| slot.oauth.as_mut()) {
                Some(tokens) if !rejected.is_empty() && tokens.access_token == rejected => {
                    tokens.forget_credential();
                    true
                }
                _ => false,
            }
        };
        if forgot && let Some((server, _)) = self.get(id) {
            let message = format!(
                "{} rejected the saved sign-in — sign in again.",
                server.name
            );
            self.record_needs_auth(&server, message);
        }
    }

    fn record_needs_auth(&self, server: &McpServerPublic, message: String) -> McpServerView {
        self.record_status(
            &server.id,
            McpRuntimeStatus::NeedsAuth,
            None,
            Some(message.clone()),
        );
        let _ = self.persist();
        self.get(&server.id)
            .map(|(s, sec)| McpServerView::from_parts(s, &sec))
            .unwrap_or_else(|| {
                let mut view =
                    McpServerView::from_parts(server.clone(), &McpServerSecrets::default());
                view.last_error = Some(message);
                view
            })
    }

    /// Connect a freshly signed-in server: handshake, list its tools, and
    /// fetch its mark, so the row lands on "Connected · N tools" with an icon
    /// without the user reaching for Refresh.
    ///
    /// Spawned rather than awaited — the OAuth callback and the poll that
    /// reports it must not sit behind a handshake — and routed through
    /// [`Self::test`], so a client that also asks for a refresh joins this
    /// probe rather than starting a second one. A probe that fails leaves the
    /// token in place and the row carrying the reason: sign-in succeeded, and
    /// Refresh can retry the connection.
    ///
    /// Doing this engine-side means every client (Settings on any device, a
    /// headless caller) gets it without choreographing the probe itself.
    pub fn spawn_post_auth_probe(&self, id: &str) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            tracing::debug!(id = %id, "mcp: no runtime for the post-sign-in probe");
            return;
        };
        let store = self.clone();
        let id = id.to_string();
        handle.spawn(async move {
            if let Err(err) = store.test(&id).await {
                tracing::warn!(id = %id, error = %err, "mcp: post-sign-in probe failed");
            }
        });
    }

    /// Take ownership of this server's probe, or hand back a watch on the one
    /// already running.
    fn claim_probe(&self, id: &str) -> Result<ProbeGuard, watch::Receiver<bool>> {
        let mut probes = self
            .inner
            .probes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match probes.get(id) {
            Some(tx) if *tx.borrow() => return Err(tx.subscribe()),
            Some(tx) => {
                tx.send_replace(true);
            }
            None => {
                probes.insert(id.to_string(), watch::Sender::new(true));
            }
        }
        Ok(ProbeGuard {
            inner: self.inner.clone(),
            id: id.to_string(),
        })
    }

    pub async fn start_oauth(&self, id: &str) -> Result<McpOAuthStart, String> {
        let (server, secrets) = self
            .get(id)
            .ok_or_else(|| format!("unknown MCP server {id}"))?;
        if server.kind != McpConnectionKind::Oauth {
            return Err("server is not an OAuth connection".into());
        }
        let url = server
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "url is required".to_string())?;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| e.to_string())?;
        let discovery = discover(&client, url).await?;
        let port = self.inner.loopback.ensure().await?;
        let redirect_uri = OAuthLoopback::redirect_uri(port);
        let (client_id, client_secret) =
            if let Some(existing) = secrets.oauth.as_ref().and_then(|t| t.client_id.clone()) {
                (
                    existing,
                    secrets.oauth.as_ref().and_then(|t| t.client_secret.clone()),
                )
            } else {
                maybe_register(
                    &client,
                    discovery.meta.registration_endpoint.as_deref(),
                    &redirect_uri,
                )
                .await?
            };
        let (verifier, challenge) = pkce_pair();
        let state = new_id();
        // Asking for scopes the resource server never advertised is a request
        // stricter authorization servers refuse outright, so its own list wins
        // whenever it published one.
        let scope = discovery.scope.as_deref().unwrap_or(FALLBACK_SCOPE);
        let authorization_url = authorization_url(
            &discovery.meta.authorization_endpoint,
            &client_id,
            &redirect_uri,
            &state,
            &challenge,
            discovery.resource.as_deref().or(Some(url)),
            Some(scope),
        );
        let pending = McpOAuthPending {
            server_id: server.id.clone(),
            authorization_url: authorization_url.clone(),
            redirect_uri: redirect_uri.clone(),
            code_verifier: verifier,
            state,
            token_endpoint: discovery.meta.token_endpoint,
            client_id,
            client_secret,
            resource: discovery.resource.or_else(|| Some(url.to_string())),
            revocation_endpoint: discovery.meta.revocation_endpoint,
        };
        self.inner
            .pending
            .lock()
            .await
            .insert(server.id.clone(), pending);
        self.set_poll(
            &server.id,
            McpOAuthPoll {
                status: McpOAuthPollStatus::Pending,
                error: None,
            },
        );
        Ok(McpOAuthStart {
            url: authorization_url,
            redirect_uri,
        })
    }

    pub async fn poll_oauth(&self, id: &str) -> Result<McpOAuthPoll, String> {
        let pending = {
            let map = self.inner.pending.lock().await;
            map.get(id).cloned()
        };
        if let Some(pending) = pending
            && let Some(code) = self.inner.loopback.take(&pending.state).await
        {
            match self.finish_oauth(pending, &code).await {
                Ok(()) => {
                    return Ok(McpOAuthPoll {
                        status: McpOAuthPollStatus::Connected,
                        error: None,
                    });
                }
                Err(err) => {
                    self.set_poll(
                        id,
                        McpOAuthPoll {
                            status: McpOAuthPollStatus::Error,
                            error: Some(err.clone()),
                        },
                    );
                    return Ok(McpOAuthPoll {
                        status: McpOAuthPollStatus::Error,
                        error: Some(err),
                    });
                }
            }
        }
        Ok(self
            .inner
            .polls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned()
            .unwrap_or(McpOAuthPoll {
                status: McpOAuthPollStatus::Pending,
                error: None,
            }))
    }

    /// Headless / pasted-code completion.
    pub async fn complete_oauth(&self, id: &str, code: &str) -> Result<McpServerView, String> {
        let pending = self
            .inner
            .pending
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| "start OAuth from Zeron first".to_string())?;
        self.finish_oauth(pending, code.trim()).await?;
        self.get(id)
            .map(|(s, sec)| McpServerView::from_parts(s, &sec))
            .ok_or_else(|| format!("unknown MCP server {id}"))
    }

    pub async fn refresh_oauth(&self, id: &str) -> Result<McpServerView, String> {
        self.refresh_if_needed(id, true)
            .await
            .map_err(|err| err.to_string())?;
        self.bump_generation();
        self.get(id)
            .map(|(s, sec)| McpServerView::from_parts(s, &sec))
            .ok_or_else(|| format!("unknown MCP server {id}"))
    }

    pub async fn revoke_oauth(&self, id: &str) -> Result<McpServerView, String> {
        let Some((server, mut secrets)) = self.get(id) else {
            return Err(format!("unknown MCP server {id}"));
        };
        if let Some(tokens) = secrets.oauth.take() {
            if let (Some(endpoint), Some(refresh)) = (
                tokens.revocation_endpoint.clone(),
                tokens.refresh_token.clone(),
            ) {
                let client = reqwest::Client::builder()
                    .timeout(Duration::from_secs(10))
                    .build()
                    .ok();
                if let Some(client) = client {
                    let body = format!("token={}", oauth::url_encode(&refresh));
                    let _ = post_form(
                        &client,
                        &endpoint,
                        &body,
                        tokens.client_secret.as_deref(),
                        tokens.client_id.as_deref().unwrap_or("zeron"),
                    )
                    .await;
                }
            }
        }
        self.secrets().insert(server.id.clone(), secrets.clone());
        self.record_status(&server.id, McpRuntimeStatus::NeedsAuth, None, None);
        self.bump_generation();
        self.persist()?;
        self.get(id)
            .map(|(s, sec)| McpServerView::from_parts(s, &sec))
            .ok_or_else(|| format!("unknown MCP server {id}"))
    }

    /// Import Cursor / Claude desktop MCP configs (values go to the secrets file).
    pub fn import_from_disk(&self) -> Result<Vec<McpServerView>, String> {
        let mut imported = Vec::new();
        for (label, value) in discover_foreign_configs() {
            let Some(map) = mcp_servers_object(&value) else {
                continue;
            };
            for (name, spec) in map {
                match parse_foreign_server(&name, spec) {
                    Ok((mut server, secrets)) => {
                        if self.servers().iter().any(|s| {
                            s.name.eq_ignore_ascii_case(&server.name)
                                && s.kind == server.kind
                                && s.command == server.command
                                && s.url == server.url
                        }) {
                            continue;
                        }
                        server.id = new_id();
                        let patch = McpSecretPatch {
                            env: secrets.env,
                            headers: secrets.headers,
                            bearer: secrets.bearer,
                            replace: true,
                        };
                        match self.upsert(server, patch) {
                            Ok(view) => imported.push(view),
                            Err(err) => tracing::warn!(
                                source = %label,
                                error = %err,
                                "skipped MCP import"
                            ),
                        }
                    }
                    Err(err) => {
                        tracing::warn!(source = %label, error = %err, "skipped MCP import entry")
                    }
                }
            }
        }
        Ok(imported)
    }

    /// Public file contents (tests: assert no tokens).
    pub fn public_json(&self) -> Result<String, String> {
        let file = ServersFile {
            servers: self.servers().clone(),
        };
        serde_json::to_string_pretty(&file).map_err(|e| e.to_string())
    }

    pub fn secrets_json(&self) -> Result<String, String> {
        let file = SecretsFile {
            servers: self.secrets().clone(),
        };
        serde_json::to_string_pretty(&file).map_err(|e| e.to_string())
    }

    async fn finish_oauth(&self, pending: McpOAuthPending, code: &str) -> Result<(), String> {
        if code.is_empty() {
            return Err("authorization code is empty".into());
        }
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| e.to_string())?;
        let body = token_exchange_body(
            code,
            &pending.redirect_uri,
            &pending.client_id,
            &pending.code_verifier,
            pending.resource.as_deref(),
        );
        let response = post_form(
            &client,
            &pending.token_endpoint,
            &body,
            pending.client_secret.as_deref(),
            &pending.client_id,
        )
        .await?;
        let tokens = response.into_tokens(
            now_ms(),
            Some(pending.client_id.clone()),
            pending.client_secret.clone(),
            pending.token_endpoint.clone(),
            pending.revocation_endpoint.clone(),
            pending.resource.clone(),
        )?;
        {
            let mut secrets = self.secrets();
            let slot = secrets.entry(pending.server_id.clone()).or_default();
            slot.oauth = Some(tokens);
        }
        self.bump_generation();
        self.inner.pending.lock().await.remove(&pending.server_id);
        // Signed in, but not yet known-good: the probe below owns the flip to
        // Connected (with a tool count and a mark) or to an honest error.
        self.record_status(&pending.server_id, McpRuntimeStatus::Connecting, None, None);
        self.set_poll(
            &pending.server_id,
            McpOAuthPoll {
                status: McpOAuthPollStatus::Connected,
                error: None,
            },
        );
        self.persist()?;
        self.spawn_post_auth_probe(&pending.server_id);
        Ok(())
    }

    /// Trade the refresh token for a fresh access token. With `force` unset
    /// this is a no-op while the stored token is still live; `force` is the
    /// 401-retry path, where the server has told us the token is dead
    /// regardless of what its `expires_in` claimed.
    ///
    /// Serialised per server: callers arriving while a refresh is in flight
    /// wait for it and then find the renewed credential already stored, rather
    /// than spending the (now rotated) refresh token a second time.
    async fn refresh_if_needed(&self, id: &str, force: bool) -> Result<(), RefreshError> {
        let stale = self
            .get(id)
            .and_then(|(_, s)| s.oauth)
            .map(|t| t.access_token);
        self.refresh_gated(id, force, stale).await
    }

    /// The upstream answered 401 to `rejected`: refresh, unless a refresh
    /// since then already replaced it (that newer token is the one to retry
    /// with, and its grant is spent).
    async fn refresh_rejected(&self, id: &str, rejected: &str) -> Result<(), RefreshError> {
        self.refresh_gated(id, true, Some(rejected.to_string())).await
    }

    async fn refresh_gated(
        &self,
        id: &str,
        force: bool,
        stale: Option<String>,
    ) -> Result<(), RefreshError> {
        let gate = self.refresh_gate(id);
        let _held = gate.lock().await;

        let Some((_, secrets)) = self.get(id) else {
            return Err(RefreshError::Rejected(format!("unknown MCP server {id}")));
        };
        let Some(tokens) = secrets.oauth.clone() else {
            return Err(RefreshError::Rejected(NOT_SIGNED_IN.into()));
        };
        // Someone refreshed while we queued: their token is the live one, and
        // the grant that produced it is already spent.
        let renewed = !tokens.access_token.is_empty()
            && stale
                .as_deref()
                .is_some_and(|prev| prev != tokens.access_token);
        if renewed
            || (!force && !tokens.needs_renewal() && !tokens.access_token.is_empty())
        {
            return Ok(());
        }
        let refresh = tokens
            .refresh_token
            .clone()
            .ok_or_else(|| RefreshError::Rejected("session expired — sign in again".into()))?;
        let endpoint = tokens.token_endpoint.clone().ok_or_else(|| {
            RefreshError::Rejected("token endpoint missing — sign in again".into())
        })?;
        let client_id = tokens.client_id.clone().unwrap_or_else(|| "zeron".into());
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| RefreshError::Unavailable(e.to_string()))?;
        let body = refresh_body(&refresh, &client_id, tokens.resource.as_deref());
        let (status, response) = post_form_detailed(
            &client,
            &endpoint,
            &body,
            tokens.client_secret.as_deref(),
            &client_id,
        )
        .await
        .map_err(RefreshError::Unavailable)?;
        // A server too busy to answer has not revoked anything; only its
        // considered "no" retires the credential.
        if status >= 500 {
            return Err(RefreshError::Unavailable(format!(
                "token endpoint returned HTTP {status}"
            )));
        }
        let mut next = response
            .into_tokens(
                now_ms(),
                Some(client_id),
                tokens.client_secret.clone(),
                endpoint,
                tokens.revocation_endpoint.clone(),
                tokens.resource.clone(),
            )
            .map_err(RefreshError::Rejected)?;
        if next.refresh_token.is_none() {
            next.refresh_token = tokens.refresh_token;
        }
        {
            let mut secrets = self.secrets();
            let slot = secrets.entry(id.to_string()).or_default();
            slot.oauth = Some(next);
        }
        self.persist().map_err(RefreshError::Unavailable)
    }

    fn refresh_gate(&self, id: &str) -> Arc<AsyncMutex<()>> {
        self.inner
            .refresh_locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(id.to_string())
            .or_default()
            .clone()
    }

    /// Renew every enabled OAuth credential inside its renewal window.
    ///
    /// Runs reach these servers through [`proxy`], which sends whatever is
    /// stored per request; a run without the proxy still bakes the header
    /// into its descriptor, which is why renewal starts well before expiry.
    /// A rejected grant is forgotten once (needs-auth); a token endpoint we
    /// cannot reach backs off and keeps the credential.
    pub async fn refresh_expiring_oauth(&self) {
        let due: Vec<String> = self
            .servers()
            .iter()
            .filter(|s| s.enabled && s.kind == McpConnectionKind::Oauth)
            .map(|s| s.id.clone())
            .collect();
        for id in due {
            if self.oauth_backoff_waiting(&id) {
                continue;
            }
            let needs = self
                .get(&id)
                .and_then(|(_, sec)| sec.oauth)
                .is_some_and(|t| t.needs_renewal() && t.refresh_token.is_some());
            if !needs {
                continue;
            }
            match self.refresh_if_needed(&id, false).await {
                Ok(()) => self.clear_oauth_backoff(&id),
                Err(RefreshError::Rejected(err)) => {
                    tracing::debug!(id = %id, error = %err, "mcp: oauth refresh rejected");
                    self.clear_oauth_backoff(&id);
                    if let Some((server, _)) = self.get(&id) {
                        self.reauth_required(&server);
                    }
                }
                Err(RefreshError::Unavailable(err)) => {
                    tracing::debug!(id = %id, error = %err, "mcp: oauth refresh unreachable");
                    self.note_oauth_backoff(&id);
                }
            }
        }
    }

    fn oauth_backoff_waiting(&self, id: &str) -> bool {
        self.inner
            .oauth_backoff
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .is_some_and(|(not_before, _)| std::time::Instant::now() < *not_before)
    }

    fn note_oauth_backoff(&self, id: &str) {
        let mut map = self
            .inner
            .oauth_backoff
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let fails = map.get(id).map(|(_, n)| n.saturating_add(1)).unwrap_or(1);
        // 30s, 60s, 2min, … capped at 15 minutes. One server, one timer.
        let shift = fails.saturating_sub(1).min(5);
        let delay = Duration::from_secs(30u64.saturating_mul(1u64 << shift));
        map.insert(id.to_string(), (std::time::Instant::now() + delay, fails));
    }

    fn clear_oauth_backoff(&self, id: &str) {
        self.inner
            .oauth_backoff
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(id);
    }

    fn record_status(
        &self,
        id: &str,
        status: McpRuntimeStatus,
        tool_count: Option<u32>,
        error: Option<String>,
    ) {
        let mut list = self.servers();
        if let Some(server) = list.iter_mut().find(|s| s.id == id) {
            server.last_status = Some(status);
            if tool_count.is_some() {
                server.last_tool_count = tool_count;
            }
            server.last_error = error;
        }
    }

    fn replace_server(&self, server: McpServerPublic) {
        let mut list = self.servers();
        if let Some(slot) = list.iter_mut().find(|s| s.id == server.id) {
            *slot = server;
        }
    }

    fn set_poll(&self, id: &str, poll: McpOAuthPoll) {
        self.inner
            .polls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id.to_string(), poll);
    }

    fn persist(&self) -> Result<(), String> {
        let public = self.public_json()?;
        let values = secret_values(&self.secrets());
        let refs: Vec<&str> = values.iter().map(String::as_str).collect();
        if json_leaks_secret(&public, &refs) || json_contains_secret_keys(&public) {
            return Err("refusing to persist: a secret leaked into mcp-servers.json".into());
        }
        let secret_text = self.secrets_json()?;
        write_private(&self.inner.secrets_path, secret_text.as_bytes())
            .map_err(|e| format!("mcp-secrets.json: {e}"))?;
        write_atomic(&self.inner.servers_path, public.as_bytes())
            .map_err(|e| format!("mcp-servers.json: {e}"))
    }
}

/// Holds one server's probe gate, releasing it on drop — including on an
/// early return or a panic, so a failed probe can never wedge the gate shut.
struct ProbeGuard {
    inner: Arc<Inner>,
    id: String,
}

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        let probes = self
            .inner
            .probes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(tx) = probes.get(&self.id) {
            tx.send_replace(false);
        }
    }
}

/// Wait for the probe another caller owns to finish.
async fn await_probe(mut rx: watch::Receiver<bool>) {
    loop {
        if !*rx.borrow_and_update() {
            return;
        }
        // The sender lives in the store, which outlives us; a closed channel
        // would only mean the store went away, so stop waiting either way.
        if rx.changed().await.is_err() {
            return;
        }
    }
}

/// Headers to send with an icon GET. Auth material only rides requests back
/// to the server's own origin — a mark hosted on a CDN must never carry the
/// user's token.
fn icon_headers(
    src: &str,
    server: &McpServerPublic,
    secrets: &McpServerSecrets,
) -> Vec<(String, String)> {
    let same_origin = match (
        icons::origin_of(src),
        server.url.as_deref().and_then(icons::origin_of),
    ) {
        (Some(icon), Some(server)) => icon.eq_ignore_ascii_case(&server),
        _ => false,
    };
    if !same_origin {
        return Vec::new();
    }
    let mut headers: Vec<(String, String)> = secrets
        .headers
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if let Some(oauth) = &secrets.oauth
        && !oauth.access_token.is_empty()
    {
        headers.push(("Authorization".into(), oauth.access_header()));
    } else if let Some(bearer) = secrets
        .bearer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        headers.push(("Authorization".into(), authorization_value(bearer)));
    }
    headers
}

/// The resolved src of a tool's best icon, if it has a usable one.
fn pick_tool_icon_src(sources: &[McpIconSource], server: &McpServerPublic) -> Option<String> {
    let icon = icons::pick_icon(sources)?;
    icons::resolve_src(&icon.src, server.url.as_deref())
}

fn apply_secret_patch(
    slot: &mut McpServerSecrets,
    server: &mut McpServerPublic,
    patch: McpSecretPatch,
) {
    if patch.replace {
        slot.env = patch.env;
        slot.headers = patch.headers;
        if let Some(bearer) = patch.bearer {
            slot.bearer = if bearer.is_empty() {
                None
            } else {
                Some(bearer)
            };
        }
    } else {
        for (k, v) in patch.env {
            if v.is_empty() {
                slot.env.remove(&k);
            } else {
                slot.env.insert(k, v);
            }
        }
        for (k, v) in patch.headers {
            if v.is_empty() {
                slot.headers.remove(&k);
            } else {
                slot.headers.insert(k, v);
            }
        }
        if let Some(bearer) = patch.bearer {
            slot.bearer = if bearer.is_empty() {
                None
            } else {
                Some(bearer)
            };
        }
    }
    server.env_names = slot.env.keys().cloned().collect();
    server.header_names = slot.headers.keys().cloned().collect();
}

fn secret_values(map: &BTreeMap<String, McpServerSecrets>) -> Vec<String> {
    let mut out = Vec::new();
    for secrets in map.values() {
        out.extend(secrets.env.values().cloned());
        out.extend(secrets.headers.values().cloned());
        if let Some(b) = &secrets.bearer {
            out.push(b.clone());
        }
        if let Some(oauth) = &secrets.oauth {
            out.push(oauth.access_token.clone());
            if let Some(r) = &oauth.refresh_token {
                out.push(r.clone());
            }
            if let Some(s) = &oauth.client_secret {
                out.push(s.clone());
            }
        }
    }
    out.retain(|s| s.len() >= 8);
    out
}

fn json_contains_secret_keys(json: &str) -> bool {
    json.contains("accessToken")
        || json.contains("refreshToken")
        || json.contains("clientSecret")
        || json.contains("\"bearer\"")
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(tmp, path)
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let tmp = path.with_extension("json.tmp");
        {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?;
            file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
            file.write_all(bytes)?;
        }
        std::fs::rename(tmp, path)?;
        std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        write_atomic(path, bytes)
    }
}

fn discover_foreign_configs() -> Vec<(String, serde_json::Value)> {
    let mut out = Vec::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let Some(home) = home else { return out };
    let candidates = [
        ("cursor", home.join(".cursor").join("mcp.json")),
        ("claude", home.join(".claude.json")),
        (
            "claude-settings",
            home.join(".claude").join("settings.json"),
        ),
    ];
    for (label, path) in candidates {
        if let Ok(text) = std::fs::read_to_string(path)
            && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
        {
            out.push((label.into(), value));
        }
    }
    out
}

fn mcp_servers_object(
    value: &serde_json::Value,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    value.get("mcpServers").and_then(|v| v.as_object()).cloned()
}

/// Which project config file an entry was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProjectSource {
    /// `.cursor/mcp.json`
    Cursor,
    /// `.mcp.json` (Claude Code)
    Claude,
    /// `.codex/config.toml`
    Codex,
}

/// The project MCP config files Zeron reads, in precedence order. All live at
/// the project root; the search walks up from a run's cwd and stops at the
/// first directory holding any of them, so unrelated ancestors never merge.
const PROJECT_CONFIG_FILES: [(ProjectSource, &str); 3] = [
    (ProjectSource::Cursor, ".cursor/mcp.json"),
    (ProjectSource::Claude, ".mcp.json"),
    (ProjectSource::Codex, ".codex/config.toml"),
];

/// One `(name, spec, source)` per server declared in a project's config,
/// deduped by name across the three formats (first wins, in the order above).
fn project_config_entries(cwd: &Path) -> Vec<ProjectEntry> {
    let Some(root) = project_config_root(cwd) else {
        return Vec::new();
    };
    let mut out: Vec<ProjectEntry> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (source, rel) in PROJECT_CONFIG_FILES {
        let path = root.join(rel);
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let servers = match source {
            ProjectSource::Codex => parse_codex_config(&text),
            _ => serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| mcp_servers_object(&v))
                .map(|map| map.into_iter().collect())
                .unwrap_or_default(),
        };
        for (name, spec) in servers {
            // First format to declare a name wins; a later file (and, for the
            // agent that owns this format, its own native load) is the accepted
            // duplicate we drop here rather than hand the agent twice.
            if !seen.insert(name.clone()) {
                continue;
            }
            out.push(ProjectEntry { name, spec, source });
        }
    }
    out
}

/// A single server as read from a project config file, before it is turned
/// into an ACP descriptor.
struct ProjectEntry {
    name: String,
    spec: serde_json::Value,
    source: ProjectSource,
}

/// The nearest ancestor of `cwd` (inclusive) that holds any project config.
fn project_config_root(cwd: &Path) -> Option<PathBuf> {
    let mut dir = Some(cwd);
    while let Some(current) = dir {
        if PROJECT_CONFIG_FILES
            .iter()
            .any(|(_, rel)| current.join(rel).is_file())
        {
            return Some(current.to_path_buf());
        }
        dir = current.parent();
    }
    None
}

/// ACP descriptors for a run's project-local config (`.cursor/mcp.json`,
/// `.mcp.json`, and `.codex/config.toml`), secrets inlined from the files.
/// These are additive to the device-global Settings → MCP list; they are never
/// persisted to the store and carry no OAuth flows.
pub fn project_acp_servers(cwd: &Path) -> Vec<serde_json::Value> {
    project_config_entries(cwd)
        .into_iter()
        .filter_map(|entry| match parse_foreign_server(&entry.name, entry.spec) {
            Ok((server, secrets)) => match acp_descriptor(&server, &secrets) {
                Ok(desc) => Some(desc),
                Err(err) => {
                    tracing::warn!(name = %entry.name, source = ?entry.source, error = %err, "skipping project MCP server");
                    None
                }
            },
            Err(err) => {
                tracing::warn!(name = %entry.name, source = ?entry.source, error = %err, "skipping project MCP entry");
                None
            }
        })
        .collect()
}

/// Normalise a Codex `config.toml` into the same `(name, spec)` JSON shape the
/// JSON configs produce, so one `parse_foreign_server` handles all three.
///
/// Codex nests servers under `[mcp_servers.NAME]` with stdio (`command`/`args`/
/// `env`/`cwd`) or HTTP (`url`/`http_headers`/`bearer_token_env_var`/`auth`)
/// keys, and an `enabled = false` flag that hides an entry without deleting it.
fn parse_codex_config(text: &str) -> Vec<(String, serde_json::Value)> {
    let Ok(root) = toml::from_str::<toml::Table>(text) else {
        return Vec::new();
    };
    let Some(servers) = root.get("mcp_servers").and_then(|v| v.as_table()) else {
        return Vec::new();
    };
    servers
        .iter()
        .filter_map(|(name, table)| {
            let table = table.as_table()?;
            // `enabled = false` is Codex's "keep the config, skip the server".
            if table.get("enabled").and_then(|v| v.as_bool()) == Some(false) {
                return None;
            }
            Some((name.clone(), codex_server_to_json(table)))
        })
        .collect()
}

fn codex_server_to_json(table: &toml::Table) -> serde_json::Value {
    let mut obj = serde_json::Map::new();
    if let Some(command) = table.get("command").and_then(|v| v.as_str()) {
        obj.insert("command".into(), serde_json::Value::from(command));
    }
    if let Some(args) = table.get("args").and_then(|v| v.as_array()) {
        let args: Vec<serde_json::Value> = args
            .iter()
            .filter_map(|v| v.as_str().map(serde_json::Value::from))
            .collect();
        obj.insert("args".into(), serde_json::Value::Array(args));
    }
    if let Some(cwd) = table.get("cwd").and_then(|v| v.as_str()) {
        obj.insert("cwd".into(), serde_json::Value::from(cwd));
    }
    if let Some(url) = table.get("url").and_then(|v| v.as_str()) {
        obj.insert("url".into(), serde_json::Value::from(url));
    }
    if table.get("auth").and_then(|v| v.as_str()) == Some("oauth") {
        obj.insert("auth".into(), serde_json::Value::from("oauth"));
    }
    obj.insert("env".into(), toml_string_map(table.get("env")));
    let mut headers = string_map_entries(table.get("http_headers"));
    // A bearer-token env var becomes an Authorization header resolved from this
    // device's environment (the same place Codex would read it).
    if let Some(var) = table.get("bearer_token_env_var").and_then(|v| v.as_str())
        && let Ok(token) = std::env::var(var)
        && !token.is_empty()
    {
        headers.insert(
            "Authorization".into(),
            serde_json::Value::from(format!("Bearer {token}")),
        );
    }
    obj.insert(
        "headers".into(),
        serde_json::Value::Object(headers.into_iter().collect()),
    );
    serde_json::Value::Object(obj)
}

/// A TOML string→string table as a JSON object (non-string values dropped).
fn toml_string_map(value: Option<&toml::Value>) -> serde_json::Value {
    serde_json::Value::Object(string_map_entries(value).into_iter().collect())
}

fn string_map_entries(value: Option<&toml::Value>) -> serde_json::Map<String, serde_json::Value> {
    let mut out = serde_json::Map::new();
    if let Some(table) = value.and_then(|v| v.as_table()) {
        for (k, v) in table {
            if let Some(s) = v.as_str() {
                out.insert(k.clone(), serde_json::Value::from(s));
            }
        }
    }
    out
}

pub fn parse_foreign_server(
    name: &str,
    spec: serde_json::Value,
) -> Result<(McpServerPublic, McpServerSecrets), String> {
    let obj = spec
        .as_object()
        .ok_or_else(|| format!("{name}: expected object"))?;
    let url = obj
        .get("url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let command = obj
        .get("command")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let typ = obj
        .get("type")
        .or_else(|| obj.get("serverType"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let kind = if typ.eq_ignore_ascii_case("oauth")
        || obj.get("auth").and_then(|v| v.as_str()) == Some("oauth")
    {
        McpConnectionKind::Oauth
    } else if url.is_some() {
        McpConnectionKind::Network
    } else {
        McpConnectionKind::Local
    };
    let mut server = McpServerPublic::new(String::new(), name, kind);
    server.command = command;
    server.url = url;
    server.args = obj
        .get("args")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    server.cwd = obj
        .get("cwd")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if typ.eq_ignore_ascii_case("sse") {
        server.transport = Some(McpHttpTransport::Sse);
    } else if server.url.is_some() {
        server.transport = Some(McpHttpTransport::StreamableHttp);
    }
    let mut secrets = McpServerSecrets::default();
    if let Some(env) = obj.get("env").and_then(|v| v.as_object()) {
        for (k, v) in env {
            if let Some(val) = v.as_str() {
                secrets.env.insert(k.clone(), val.to_string());
            }
        }
    }
    if let Some(headers) = obj.get("headers").and_then(|v| v.as_object()) {
        for (k, v) in headers {
            if let Some(val) = v.as_str() {
                secrets.headers.insert(k.clone(), val.to_string());
            }
        }
    }
    server.env_names = secrets.env.keys().cloned().collect();
    server.header_names = secrets.headers.keys().cloned().collect();
    server.validate()?;
    Ok((server, secrets))
}

// ---- runs ------------------------------------------------------------------

fn registry() -> &'static Mutex<HashMap<String, McpStore>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, McpStore>>> = OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

/// The store of the engine core serving `device_id`, if one registered.
pub fn store_for(device_id: &str) -> Option<McpStore> {
    registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(device_id)
        .cloned()
}

/// The registered store that holds server `id`. Ids are minted per server,
/// so a process running one engine has at most one.
fn store_holding(id: &str) -> Option<McpStore> {
    registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .values()
        .find(|store| store.servers().iter().any(|s| s.id == id))
        .cloned()
}

/// Harnesses that take the user's servers from Zeron: the ACP drivers, whose
/// agents get MCP servers only through `session/new`, and Cursor, whose SDK
/// shim takes them as `mcpServers`. Apple's on-device model has no tool use,
/// so it is left out.
pub fn takes_user_servers(harness: HarnessId) -> bool {
    matches!(
        harness,
        HarnessId::Cursor
            | HarnessId::Devin
            | HarnessId::Grok
            | HarnessId::Hermes
            | HarnessId::Pi
            | HarnessId::Antigravity
    )
}

/// [`McpStore::generation`] of the store serving `device_id` (0 when none
/// registered). Read before [`scope_run`] resolves the servers, never after: a
/// change landing in between then costs one extra reload, rather than marking
/// current a session that was handed the old set.
pub fn generation(device_id: &str) -> u64 {
    store_for(device_id).map_or(0, |store| store.generation())
}

/// Whether a live run must be replaced rather than handed the next prompt:
/// its harness takes the user's servers and Settings → MCP moved past
/// `established`. Only when `idle` — between turns with nothing owed: a
/// working turn, or one waiting on a question, is never cut off for this, and
/// a prompt steered in mid-turn owns the next turn on its child (replacing the
/// run under it would be a deliberate stop). The first prompt after that
/// settles does the reload.
pub fn session_stale(device_id: &str, harness: HarnessId, established: u64, idle: bool) -> bool {
    idle && takes_user_servers(harness) && generation(device_id) != established
}

/// Run `fut` (a `Harness::run`) with this device's user MCP servers in scope
/// for the ACP driver to hand the agent. A no-op for every other harness.
/// `proxy` is this engine's served IPC port and agent token, when it has one;
/// without it OAuth servers are handed their bearer directly.
pub async fn scope_run<F: Future>(
    device_id: &str,
    chat_id: &str,
    harness: HarnessId,
    run_cwd: &str,
    proxy: Option<McpProxyEndpoint>,
    fut: F,
) -> F::Output {
    let servers = if takes_user_servers(harness) {
        match store_for(device_id) {
            Some(store) => store.run_servers(run_cwd, chat_id, proxy.as_ref()).await,
            None => tag_descriptors_with_chat(project_acp_servers(Path::new(run_cwd)), chat_id),
        }
    } else {
        Vec::new()
    };
    zeron_harness::mcp_client::scope_user_servers(servers, fut).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_local_and_network_foreign_shapes() {
        let (local, secrets) = parse_foreign_server(
            "github",
            serde_json::json!({
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-github"],
                "env": { "GITHUB_TOKEN": "ghp_disk" }
            }),
        )
        .unwrap();
        assert_eq!(local.kind, McpConnectionKind::Local);
        assert_eq!(local.command.as_deref(), Some("npx"));
        assert_eq!(
            secrets.env.get("GITHUB_TOKEN").map(String::as_str),
            Some("ghp_disk")
        );

        let (net, _) = parse_foreign_server(
            "linear",
            serde_json::json!({ "url": "https://mcp.linear.app/mcp" }),
        )
        .unwrap();
        assert_eq!(net.kind, McpConnectionKind::Network);
        assert_eq!(net.transport, Some(McpHttpTransport::StreamableHttp));
    }

    #[test]
    fn codex_config_maps_stdio_http_and_skips_disabled() {
        let toml = r#"
[mcp_servers.github]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
cwd = "/repo"

[mcp_servers.github.env]
GITHUB_TOKEN = "ghp_disk"

[mcp_servers.linear]
url = "https://mcp.linear.app/mcp"
auth = "oauth"

[mcp_servers.linear.http_headers]
X-Custom = "1"

[mcp_servers.retired]
command = "old"
enabled = false
"#;
        let mut got = parse_codex_config(toml);
        got.sort_by(|a, b| a.0.cmp(&b.0));
        // `enabled = false` is dropped entirely.
        assert_eq!(
            got.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            ["github", "linear"]
        );

        let (github, gh_secrets) = parse_foreign_server("github", got[0].1.clone()).unwrap();
        assert_eq!(github.kind, McpConnectionKind::Local);
        assert_eq!(github.command.as_deref(), Some("npx"));
        assert_eq!(github.cwd.as_deref(), Some("/repo"));
        assert_eq!(
            gh_secrets.env.get("GITHUB_TOKEN").map(String::as_str),
            Some("ghp_disk")
        );

        let (linear, ln_secrets) = parse_foreign_server("linear", got[1].1.clone()).unwrap();
        assert_eq!(linear.kind, McpConnectionKind::Oauth);
        assert_eq!(linear.url.as_deref(), Some("https://mcp.linear.app/mcp"));
        assert_eq!(
            ln_secrets.headers.get("X-Custom").map(String::as_str),
            Some("1")
        );
    }

    #[test]
    fn codex_bearer_env_var_becomes_authorization_header() {
        // Set a unique var so a leftover from another test can't leak in.
        let var = "ZERON_TEST_CODEX_BEARER";
        // SAFETY: single-threaded test; no other thread reads this var.
        unsafe { std::env::set_var(var, "secret-token") };
        let toml = format!(
            r#"
[mcp_servers.remote]
url = "https://example.com/mcp"
bearer_token_env_var = "{var}"
"#
        );
        let got = parse_codex_config(&toml);
        let (_, secrets) = parse_foreign_server("remote", got[0].1.clone()).unwrap();
        assert_eq!(
            secrets.headers.get("Authorization").map(String::as_str),
            Some("Bearer secret-token")
        );
        unsafe { std::env::remove_var(var) };
    }

    #[test]
    fn project_union_dedups_first_wins_across_formats() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".cursor")).unwrap();
        std::fs::create_dir_all(root.join(".codex")).unwrap();
        // `shared` is declared in all three; cursor wins. Each file also brings
        // one unique server.
        std::fs::write(
            root.join(".cursor").join("mcp.json"),
            r#"{"mcpServers":{"shared":{"url":"https://cursor.example/mcp"},"only_cursor":{"command":"c"}}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join(".mcp.json"),
            r#"{"mcpServers":{"shared":{"url":"https://claude.example/mcp"},"only_claude":{"command":"cl"}}}"#,
        )
        .unwrap();
        std::fs::write(
            root.join(".codex").join("config.toml"),
            "[mcp_servers.shared]\ncommand = \"codex\"\n[mcp_servers.only_codex]\ncommand = \"cx\"\n",
        )
        .unwrap();

        let entries = project_config_entries(root);
        let by_name: BTreeMap<&str, &ProjectEntry> =
            entries.iter().map(|e| (e.name.as_str(), e)).collect();
        assert_eq!(
            by_name.keys().copied().collect::<Vec<_>>(),
            ["only_claude", "only_codex", "only_cursor", "shared"]
        );
        // First-wins: `shared` came from Cursor's file.
        let shared = by_name["shared"];
        assert_eq!(shared.source, ProjectSource::Cursor);
        assert_eq!(
            shared.spec.get("url").and_then(|v| v.as_str()),
            Some("https://cursor.example/mcp")
        );

        // The run injection reflects the same union.
        assert_eq!(project_acp_servers(root).len(), 4);
    }

    /// Reads leave the generation alone: listing happens every time Settings
    /// or the Tools popover opens, and moving it there would reload every
    /// parked session on its next prompt for nothing.
    #[test]
    fn settings_changes_move_the_generation_and_reads_do_not() {
        let data = tempfile::tempdir().unwrap();
        let store = McpStore::empty_for_tests(data.path());
        let mut server = McpServerPublic::new("", "Ora Browser", McpConnectionKind::Network);
        server.url = Some("http://127.0.0.1:47100/mcp".into());

        let before = store.generation();
        let id = store
            .upsert(server, McpSecretPatch::default())
            .unwrap()
            .server
            .id;
        let added = store.generation();
        assert!(added > before, "adding a server");

        let _ = store.list();
        let _ = store.view(&id);
        let _ = store.enabled_acp_servers();
        assert_eq!(store.generation(), added, "reads");

        store.set_enabled(&id, false).unwrap();
        let disabled = store.generation();
        assert!(disabled > added, "an enable toggle");

        store.delete(&id).unwrap();
        assert!(store.generation() > disabled, "a delete");
    }

    #[test]
    fn project_config_walks_up_to_the_root_holding_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(
            root.join(".mcp.json"),
            r#"{"mcpServers":{"srv":{"command":"x"}}}"#,
        )
        .unwrap();
        let nested = root.join("packages").join("app").join("src");
        std::fs::create_dir_all(&nested).unwrap();

        let entries = project_config_entries(&nested);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "srv");
        assert_eq!(entries[0].source, ProjectSource::Claude);
    }
}
