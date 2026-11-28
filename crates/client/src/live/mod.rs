//! Live mode: the edge transports behind [`crate::Client`].
//!
//! - registry: `RegistryClient` over the shared [`zeron_doc::RegistryDoc`]
//!   (WS + HTTPS pull/push), persisted in the docs store, presence beats,
//!   sidebar-pin reconciliation once synced;
//! - rooms ([`room`]): one chat2 `ChatClient` per open session;
//! - relay ([`relay`]): host RPCs over the device room (`LinkCache`),
//!   chunked uploads / attachment reads, PR-status watches;
//! - escorts ([`escort`]): `pending://` attachment bytes pushed to the host.
//!
//! Every loop here retries forever with bounded backoff that event wakes
//! (system resume, any successful dial, OS path restored, token change) cut
//! short — the legacy client's one-shot chat join left chats dark until a
//! relaunch.

pub(crate) mod catchup;
pub(crate) mod delivery;
pub(crate) mod direct;
pub(crate) mod escort;
pub(crate) mod held;
pub(crate) mod path_gate;
pub(crate) mod relay;
pub(crate) mod room;
#[cfg(test)]
mod tests;
pub(crate) mod urls;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use zeron_doc::{PersistBatch, REGISTRY_DOC_ID, RegistryDoc};
use zeron_sync::{
    DocsStore, RegistryClient, RegistryEvent, RegistryTransport, RegistryTuning, RegistryWrite,
    StoreError, SyncError, UrlProvider,
};

use crate::client::ClientInner;
use crate::error::{ClientError, Result};
use crate::workspace::{WorkspaceStore, decode_rows};
use crate::{lock, now_ms};

/// First-join retry curve (engine workspace_host JOIN_RETRY_*).
pub(crate) const JOIN_RETRY_BASE: Duration = Duration::from_millis(500);
pub(crate) const JOIN_RETRY_CAP: Duration = Duration::from_secs(16);
/// This device's presence beat cadence.
const PRESENCE_INTERVAL: Duration = Duration::from_secs(15);
/// Registry save debounce after a local write. A save writes only the rows
/// changed since the last one (`RegistryDoc::take_persist_batch`), so the
/// window only batches, it no longer amortizes a whole-registry rewrite.
const REGISTRY_SAVE_DEBOUNCE: Duration = Duration::from_secs(2);
/// Remote applies only refresh the warm-start replica on disk; a busy fleet
/// delivers several a second. They coalesce over this window (a local write
/// still saves within `REGISTRY_SAVE_DEBOUNCE`; backgrounding flushes at
/// once). A replica this stale only costs a larger pull from its cursor on
/// the next launch.
const REGISTRY_REMOTE_SAVE_DEBOUNCE: Duration = Duration::from_secs(10);
/// While the OS says there is no path, backoffs park at least this long
/// (any online event still cuts them short).
const OFFLINE_PARK: Duration = Duration::from_secs(30);
/// Backgrounding: how long own writes still in flight (registry ops, room
/// pushes) may hold their sockets before everything closes regardless.
pub(crate) const BACKGROUND_DRAIN: Duration = Duration::from_secs(8);
const BACKGROUND_POLL: Duration = Duration::from_millis(250);

/// Sleep `wait` (jittered), cut short by wake/online events. `false` when
/// cancelled.
pub(crate) async fn wait_backoff(cancel: &CancellationToken, wait: Duration) -> bool {
    let mut wake = zeron_sync::wake::subscribe();
    let mut online = zeron_sync::wake::subscribe_online();
    while online.try_recv().is_ok() {}
    let jitter = Duration::from_millis((now_ms().unsigned_abs() % 250) + 1);
    let wait = if zeron_sync::wake::path_is_offline() {
        wait.max(OFFLINE_PARK)
    } else {
        wait + jitter
    };
    tokio::select! {
        _ = cancel.cancelled() => return false,
        _ = tokio::time::sleep(wait) => {}
        _ = wake.recv() => {}
        _ = online.recv() => {}
    }
    tokio::select! {
        _ = cancel.cancelled() => false,
        _ = zeron_sync::wake::until_awake() => true,
    }
}

/// Fresh bearer for every dial/request, from the client's token provider.
#[derive(Clone)]
pub(crate) struct Bearer(pub(crate) Weak<ClientInner>);

impl Bearer {
    pub(crate) async fn get(&self) -> std::result::Result<String, SyncError> {
        let Some(inner) = self.0.upgrade() else {
            return Err(SyncError::Closed);
        };
        match inner.tokens.bearer().await {
            Ok(token) => Ok(token),
            Err(ClientError::Auth(reason)) => Err(SyncError::Auth(reason)),
            Err(err) => Err(SyncError::TemporarilyUnavailable(err.to_string())),
        }
    }
}

#[async_trait::async_trait]
impl zeron_rpc::TokenSource for Bearer {
    async fn token(&self) -> std::result::Result<String, zeron_rpc::TokenError> {
        match self.get().await {
            Ok(token) => Ok(token),
            Err(SyncError::Auth(_) | SyncError::Closed) => Err(zeron_rpc::TokenError::SignedOut),
            Err(err) => Err(zeron_rpc::TokenError::TemporarilyUnavailable(
                err.to_string(),
            )),
        }
    }
}

struct RegistryUrl {
    bearer: Bearer,
    edge: String,
    org_id: String,
    device_id: String,
}

impl UrlProvider for RegistryUrl {
    fn url(&self) -> BoxFuture<'static, std::result::Result<String, SyncError>> {
        let bearer = self.bearer.clone();
        let (edge, org, device) = (
            self.edge.clone(),
            self.org_id.clone(),
            self.device_id.clone(),
        );
        Box::pin(async move {
            let token = bearer.get().await?;
            Ok(urls::registry_ws(&edge, &org, &token, &device))
        })
    }
}

/// HTTPS pull (doubles as a presence beat) / push.
struct RegistryHttp {
    bearer: Bearer,
    edge: String,
    org_id: String,
    device_id: String,
    relay: bool,
}

fn http_err(err: reqwest::Error) -> SyncError {
    SyncError::WebSocket(err.to_string())
}

impl RegistryTransport for RegistryHttp {
    fn fetch(&self, since: u64) -> BoxFuture<'static, std::result::Result<String, SyncError>> {
        let bearer = self.bearer.clone();
        let url = urls::registry_rows(&self.edge, &self.org_id, &self.device_id, since, self.relay);
        Box::pin(async move {
            let token = bearer.get().await?;
            let response = crate::auth::http()
                .get(url)
                .bearer_auth(token)
                .send()
                .await
                .map_err(http_err)?;
            if !response.status().is_success() {
                return Err(SyncError::Protocol(format!(
                    "registry pull http {}",
                    response.status()
                )));
            }
            response.text().await.map_err(http_err)
        })
    }

    fn push(&self, body: String) -> BoxFuture<'static, std::result::Result<String, SyncError>> {
        let bearer = self.bearer.clone();
        let url = urls::registry_push(&self.edge, &self.org_id, &self.device_id);
        Box::pin(async move {
            let token = bearer.get().await?;
            let response = crate::auth::http()
                .post(url)
                .bearer_auth(token)
                .header("content-type", "application/json")
                .body(body)
                .send()
                .await
                .map_err(http_err)?;
            if !response.status().is_success() {
                return Err(SyncError::Protocol(format!(
                    "registry push http {}",
                    response.status()
                )));
            }
            response.text().await.map_err(http_err)
        })
    }
}

/// Raw registry posture sampled by the connectivity recompute.
#[derive(Debug, Clone, Default)]
pub(crate) struct RegistryPosture {
    pub connected: bool,
    pub synced: bool,
    pub retry_at_ms: Option<i64>,
    pub last_failure: Option<String>,
}

pub(crate) struct LiveBackend {
    pub(crate) edge: String,
    pub(crate) store: Arc<DocsStore>,
    registry: Mutex<Option<RegistryClient>>,
    /// Cancels the current registry join/event loop (backgrounding closes
    /// the socket; the foreground return spawns a fresh loop).
    registry_cancel: Mutex<CancellationToken>,
    /// Background/foreground transitions so far: a drain started by an
    /// older background stands down when the app is back.
    background_gen: AtomicU64,
    /// Stale-chat catch-up over the registry's head markers.
    pub(crate) catchup: catchup::CatchUp,
    /// First-join retry deadline while the registry has never joined.
    registry_retry_at: AtomicI64,
    registry_failure: Mutex<Option<String>>,
    registry_save: Arc<Notify>,
    registry_save_gate: Mutex<()>,
    registry_dirty: Arc<AtomicBool>,
    /// The pending save holds a local write (save within the short window).
    registry_dirty_local: Arc<AtomicBool>,
    last_liveness_probe: AtomicI64,
    pub(crate) relay: relay::Relay,
    /// Direct peer connections (terminals), started with the backend.
    pub(crate) direct: std::sync::OnceLock<Option<zeron_preview::viewer::ViewerPeers>>,
    pub(crate) escorts: escort::Escorts,
    pub(crate) held: held::HeldSends,
    pub(crate) delivery_wake: Arc<Notify>,
    cancel: CancellationToken,
}

impl LiveBackend {
    /// Open the docs store and restore the registry replica (instant, local).
    ///
    /// The replica is read from the per-row table — warm rows only; archived
    /// chats stay cold on disk until something asks for them. A store still
    /// holding the legacy `registry1` blob is migrated here, once: parsed,
    /// its archived chats demoted, and every row written to the table.
    pub(crate) fn open(
        data_dir: &std::path::Path,
        device_id: &str,
    ) -> Result<(DocsStore, RegistryDoc)> {
        std::fs::create_dir_all(data_dir).map_err(|e| ClientError::Storage(e.to_string()))?;
        let store = DocsStore::open(data_dir).map_err(|e| ClientError::Storage(e.to_string()))?;
        let registry = Self::load_registry(&store, device_id);
        Ok((store, registry))
    }

    fn load_registry(store: &DocsStore, device_id: &str) -> RegistryDoc {
        let fresh = || {
            let mut doc = RegistryDoc::new(device_id.to_owned());
            doc.enable_cold_archive();
            doc
        };
        match store.load_registry() {
            Ok(Some(load)) => {
                match RegistryDoc::from_stored(&load.meta, &load.warm, load.cold_ids, device_id) {
                    Ok(mut doc) => {
                        // Queued writes to cold chats must show in the
                        // overlay: those chats start warm.
                        let pending = doc.cold_ids_with_pending();
                        if !pending.is_empty() {
                            match store.load_registry_chat_rows(&pending) {
                                Ok(rows) => doc.warm_rows(decode_rows(&rows)),
                                Err(err) => {
                                    tracing::warn!(error = %err, "registry: cold rows with queued writes not loaded")
                                }
                            }
                        }
                        doc
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "registry rows unreadable; starting fresh");
                        fresh()
                    }
                }
            }
            Ok(None) => match store.load_snapshot(REGISTRY_DOC_ID) {
                Ok(Some(bytes)) => match RegistryDoc::from_bytes(&bytes, device_id) {
                    Ok(mut doc) => {
                        let demoted = doc.demote_archived();
                        doc.mark_persist_all();
                        match doc
                            .take_persist_batch()
                            .map_err(|err| err.to_string())
                            .and_then(|batch| {
                                store.save_registry_batch(&batch).map_err(|err| {
                                    // The blob stays; the first save retries.
                                    doc.restore_persist_batch(batch);
                                    err.to_string()
                                })
                            }) {
                            Ok(write) => tracing::info!(
                                rows = write.rows,
                                bytes = write.bytes,
                                blob_bytes = bytes.len(),
                                cold_chats = demoted,
                                "registry: migrated the snapshot blob to per-row storage"
                            ),
                            Err(err) => {
                                tracing::warn!(error = %err, "registry: blob migration failed");
                            }
                        }
                        doc
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "registry snapshot unreadable; starting fresh");
                        fresh()
                    }
                },
                _ => fresh(),
            },
            Err(err) => {
                tracing::warn!(error = %err, "registry rows unreadable; starting fresh");
                fresh()
            }
        }
    }

    pub(crate) fn new(inner: &Arc<ClientInner>, store: Arc<DocsStore>) -> Self {
        let bearer = Bearer(Arc::downgrade(inner));
        let edge = inner.config.edge_base().to_owned();
        Self {
            relay: relay::Relay::new(inner, &edge, bearer),
            direct: std::sync::OnceLock::new(),
            escorts: escort::Escorts::new(&inner.config.data_dir),
            held: held::HeldSends::default(),
            delivery_wake: Arc::new(Notify::new()),
            edge,
            store,
            registry: Mutex::new(None),
            registry_cancel: Mutex::new(inner.cancel.child_token()),
            background_gen: AtomicU64::new(0),
            catchup: catchup::CatchUp::new(),
            registry_retry_at: AtomicI64::new(0),
            registry_failure: Mutex::new(None),
            registry_save: Arc::new(Notify::new()),
            registry_save_gate: Mutex::new(()),
            registry_dirty: Arc::new(AtomicBool::new(false)),
            registry_dirty_local: Arc::new(AtomicBool::new(false)),
            last_liveness_probe: AtomicI64::new(0),
            cancel: inner.cancel.child_token(),
        }
    }

    pub(crate) fn bearer(inner: &Arc<ClientInner>) -> Bearer {
        Bearer(Arc::downgrade(inner))
    }

    /// Spawn the registry join/event loop, the presence beat, and the
    /// registry saver.
    pub(crate) fn start(&self, inner: &Arc<ClientInner>) {
        // Direct peers are constructed once the platform has reported a
        // path, but dial signaling only when a terminal wants them
        // (`ViewerPeers::lease`).
        let path = inner.path_gate();
        let weak = Arc::downgrade(inner);
        let cancel = self.cancel.clone();
        crate::runtime::shared().spawn(async move {
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = path.ready() => {}
            }
            let Some(inner) = weak.upgrade() else { return };
            if let Some(live) = inner.live() {
                let _ = live.direct.set(direct::start(&inner));
            }
        });
        self.spawn_registry(inner);
        self.spawn_registry_saver(inner);
        self.escorts.respawn(inner);
        self.held.resume(inner);
        delivery::start(inner, self.delivery_wake.clone(), self.cancel.clone());
        self.catchup.start(inner, self.cancel.clone());
    }

    /// The direct peers, when they started.
    pub(crate) fn direct(&self) -> Option<&zeron_preview::viewer::ViewerPeers> {
        self.direct.get().and_then(Option::as_ref)
    }

    pub(crate) fn stop(&self) {
        if let Some(direct) = self.direct() {
            direct.stop();
        }
        self.cancel.cancel();
        if let Some(client) = lock(&self.registry).take() {
            crate::runtime::shared().spawn(client.shutdown());
        }
        self.relay.shutdown();
        self.flush_registry_now_with(None);
    }

    /// Whether the registry socket (or its join loop) is up.
    pub(crate) fn registry_running(&self) -> bool {
        !lock(&self.registry_cancel).is_cancelled()
    }

    /// Own registry writes not yet acknowledged by the edge.
    fn registry_pending(&self, inner: &ClientInner) -> usize {
        inner.workspace.mutate(|doc| doc.pending_len())
    }

    /// Backgrounding: let writes in flight finish (bounded by
    /// [`BACKGROUND_DRAIN`]), then close every socket — rooms, registry,
    /// idle device links. Nothing is kept warm in the background; the
    /// foreground return reconnects the registry once and catches up what
    /// went stale.
    pub(crate) fn background(&self, inner: &Arc<ClientInner>) {
        let generation = self.background_gen.fetch_add(1, Ordering::AcqRel) + 1;
        self.relay.drop_idle_links();
        // Rooms without pushes in flight close at once.
        inner.reconcile_rooms();
        let weak = Arc::downgrade(inner);
        let cancel = self.cancel.clone();
        crate::runtime::shared().spawn(async move {
            let started = tokio::time::Instant::now();
            loop {
                let Some(inner) = weak.upgrade() else { return };
                let Some(live) = inner.live() else { return };
                if live.background_gen.load(Ordering::Acquire) != generation {
                    return; // back in front (or backgrounded again) meanwhile
                }
                let draining = inner.rooms_with_pending_pushes() > 0
                    || live.registry_pending(&inner) > 0;
                if !draining || started.elapsed() >= BACKGROUND_DRAIN {
                    if draining {
                        tracing::debug!("background drain window over; closing sockets with writes still in flight");
                    }
                    live.close_everything(&inner);
                    return;
                }
                drop(inner);
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(BACKGROUND_POLL) => {}
                }
            }
        });
    }

    /// Close the rooms, the registry socket and idle device links now.
    fn close_everything(&self, inner: &Arc<ClientInner>) {
        for core in inner.cores() {
            core.close_room();
        }
        self.suspend_registry();
        self.relay.drop_idle_links();
    }

    /// Stop the registry loop and shut its socket; `resume_registry`
    /// starts a fresh one.
    fn suspend_registry(&self) {
        lock(&self.registry_cancel).cancel();
        if let Some(client) = lock(&self.registry).take() {
            crate::runtime::shared().spawn(client.shutdown());
        }
    }

    /// Foreground return: back to one registry socket (a fresh join loop
    /// when the background closed it), the rooms attached views want, and
    /// a stale-only catch-up of the rest.
    pub(crate) fn foreground(&self, inner: &Arc<ClientInner>) {
        self.background_gen.fetch_add(1, Ordering::AcqRel);
        if !self.registry_running() && !self.cancel.is_cancelled() {
            *lock(&self.registry_cancel) = self.cancel.child_token();
            self.spawn_registry(inner);
        }
        inner.reconcile_rooms();
        self.catchup.schedule_now();
    }

    pub(crate) fn registry_posture(&self) -> RegistryPosture {
        match lock(&self.registry).as_ref() {
            Some(client) => {
                let stats = client.stats();
                let reconnect = client.reconnect_state();
                RegistryPosture {
                    connected: stats.connected,
                    synced: stats.synced,
                    retry_at_ms: (reconnect.retry_at_ms > 0).then_some(reconnect.retry_at_ms),
                    last_failure: reconnect.last_failure,
                }
            }
            None => {
                let at = self.registry_retry_at.load(Ordering::Acquire);
                RegistryPosture {
                    connected: false,
                    synced: false,
                    retry_at_ms: (at > 0).then_some(at),
                    last_failure: lock(&self.registry_failure).clone(),
                }
            }
        }
    }

    /// Remote devices' live presence (within the registry's TTL).
    pub(crate) fn presence(&self) -> Option<HashMap<String, i64>> {
        lock(&self.registry).as_ref().map(RegistryClient::presence)
    }

    /// Local registry write landed: push now, persist soon.
    pub(crate) fn registry_written(&self) {
        if let Some(client) = lock(&self.registry).as_ref() {
            client.nudge();
        }
        self.registry_dirty_local.store(true, Ordering::Release);
        self.mark_registry_dirty();
    }

    /// A remote apply changed the replica: save it, coalesced.
    pub(crate) fn mark_registry_dirty(&self) {
        self.registry_dirty.store(true, Ordering::Release);
        self.registry_save.notify_one();
    }

    /// Cheap edge reachability check (`GET /health`, 3s): a 200 un-parks
    /// every backoff in the process at once (legacy `probeEdgeHealth`).
    pub(crate) fn probe_health(&self) {
        let url = urls::health(&self.edge);
        crate::runtime::shared().spawn(async move {
            let ok = crate::auth::http()
                .get(url)
                .timeout(Duration::from_secs(3))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success());
            if ok {
                zeron_sync::wake::notify_online();
            }
        });
    }

    /// Deaf-socket guard (called from the 1 Hz tick): a connected registry
    /// that hasn't PUSHED anything for a minute — while other devices beat
    /// every 15s — gets a deadline-checked probe (≤ one per minute).
    pub(crate) fn check_registry_liveness(&self, peers_known: bool) {
        if !peers_known {
            return;
        }
        let guard = lock(&self.registry);
        let Some(client) = guard.as_ref() else { return };
        let stats = client.stats();
        let now = now_ms();
        let last_probe = self.last_liveness_probe.load(Ordering::Acquire);
        if stats.connected
            && stats.last_pushed_ms > 0
            && now - stats.last_pushed_ms > 60_000
            && now - last_probe > 60_000
        {
            self.last_liveness_probe.store(now, Ordering::Release);
            client.probe();
        }
    }

    /// Foreground / network restored: probe the registry now.
    pub(crate) fn kick(&self) {
        if let Some(client) = lock(&self.registry).as_ref() {
            if client.stats().connected {
                client.probe();
            } else {
                client.redial();
            }
        }
        zeron_sync::wake::notify_online();
    }

    fn flush_registry_now_with(&self, inner: Option<&ClientInner>) {
        if !self.registry_dirty.swap(false, Ordering::AcqRel) {
            return;
        }
        self.registry_dirty_local.store(false, Ordering::Release);
        let Some(inner) = inner else { return };
        if let Err(err) = self.persist_registry(inner) {
            self.registry_dirty.store(true, Ordering::Release);
            tracing::warn!(error = %err, "registry snapshot save failed");
        }
    }

    /// Write the rows changed since the last save (plus the meta document)
    /// in one transaction. Serialized, so a debounced older batch cannot
    /// land after a newer one.
    pub(crate) fn persist_registry(&self, inner: &ClientInner) -> Result<()> {
        let _gate = lock(&self.registry_save_gate);
        persist_batch(&inner.workspace, |batch| {
            self.store.save_registry_batch(batch)
        })
    }

    /// Persist the registry now (backgrounding).
    pub(crate) fn flush_registry(&self, inner: &ClientInner) {
        self.flush_registry_now_with(Some(inner));
    }

    fn spawn_registry_saver(&self, inner: &Arc<ClientInner>) {
        let weak = Arc::downgrade(inner);
        let cancel = self.cancel.clone();
        let wake = self.registry_save.clone();
        let dirty = self.registry_dirty.clone();
        let local = self.registry_dirty_local.clone();
        crate::runtime::shared().spawn(async move {
            loop {
                // Register before checking so a notify can't slip by.
                let wait = wake.notified();
                if !dirty.load(Ordering::Acquire) {
                    tokio::select! {
                        _ = cancel.cancelled() => return,
                        _ = wait => {}
                    }
                }
                // Remote applies wait the long window, but a local write
                // arriving meanwhile shortens it to the short one.
                let started = tokio::time::Instant::now();
                loop {
                    let window = if local.load(Ordering::Acquire) {
                        REGISTRY_SAVE_DEBOUNCE
                    } else {
                        REGISTRY_REMOTE_SAVE_DEBOUNCE
                    };
                    let deadline = started + window;
                    let wait = wake.notified();
                    tokio::select! {
                        _ = cancel.cancelled() => break,
                        _ = tokio::time::sleep_until(deadline) => break,
                        _ = wait => {}
                    }
                }
                let Some(inner) = weak.upgrade() else { return };
                let weak_inner = Arc::downgrade(&inner);
                drop(inner);
                let _ = tokio::task::spawn_blocking(move || {
                    if let Some(inner) = weak_inner.upgrade()
                        && let Some(live) = inner.live()
                    {
                        live.flush_registry(&inner);
                    }
                })
                .await;
                if cancel.is_cancelled() {
                    return;
                }
            }
        });
    }

    fn spawn_registry(&self, inner: &Arc<ClientInner>) {
        let weak = Arc::downgrade(inner);
        let cancel = lock(&self.registry_cancel).clone();
        let provider: Arc<dyn UrlProvider> = Arc::new(RegistryUrl {
            bearer: Self::bearer(inner),
            edge: self.edge.clone(),
            org_id: inner.credentials.org_id().to_owned(),
            device_id: inner.config.device_id.clone(),
        });
        let transport: Arc<dyn RegistryTransport> = Arc::new(RegistryHttp {
            bearer: Self::bearer(inner),
            edge: self.edge.clone(),
            org_id: inner.credentials.org_id().to_owned(),
            device_id: inner.config.device_id.clone(),
            relay: inner.config.relay_layer,
        });
        let doc = inner.workspace.doc().clone();
        let device_id = inner.config.device_id.clone();
        let path = inner.path_gate();
        crate::runtime::shared().spawn(async move {
            let mut backoff = JOIN_RETRY_BASE;
            let client = loop {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = path.ready() => {}
                }
                let attempt = RegistryClient::connect_via_transport(
                    provider.clone(),
                    doc.clone(),
                    &device_id,
                    RegistryTuning::default(),
                    transport.clone(),
                );
                let result = tokio::select! {
                    _ = cancel.cancelled() => return,
                    result = tokio::time::timeout(Duration::from_secs(60), attempt) => result,
                };
                let failure = match result {
                    Ok(Ok(client)) => break client,
                    Ok(Err(err)) => err.to_string(),
                    Err(_) => "registry join timed out".to_owned(),
                };
                let Some(inner) = weak.upgrade() else { return };
                if let Some(live) = inner.live() {
                    *lock(&live.registry_failure) = Some(failure);
                    live.registry_retry_at
                        .store(now_ms() + backoff.as_millis() as i64, Ordering::Release);
                }
                drop(inner);
                if !wait_backoff(&cancel, backoff).await {
                    return;
                }
                backoff = (backoff * 2).min(JOIN_RETRY_CAP);
            };
            client.set_presence(now_ms());
            let mut events = client.events();
            {
                let Some(inner) = weak.upgrade() else { return };
                let Some(live) = inner.live() else { return };
                if cancel.is_cancelled() {
                    // Backgrounded while joining: this socket is not wanted.
                    crate::runtime::shared().spawn(client.shutdown());
                    return;
                }
                live.registry_retry_at.store(0, Ordering::Release);
                *lock(&live.registry_failure) = None;
                *lock(&live.registry) = Some(client);
                drop(inner);
            }
            if let Some(inner) = weak.upgrade() {
                inner.registry_changed();
                if let Some(live) = inner.live() {
                    // A (re)join is the moment heads may have moved unseen.
                    live.catchup.schedule_now();
                }
            }
            let mut beat = tokio::time::interval(PRESENCE_INTERVAL);
            beat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            beat.tick().await;
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = beat.tick() => {
                        let Some(inner) = weak.upgrade() else { return };
                        // Not suspended isn't the same as in use: Android can leave a
                        // backgrounded process running for hours, and each beat wakes the radio.
                        if inner.is_foreground()
                            && let Some(live) = inner.live()
                            && let Some(client) = lock(&live.registry).as_ref()
                        {
                            client.set_presence(now_ms());
                        }
                        inner.presence_changed();
                    }
                    event = events.recv() => {
                        let Some(inner) = weak.upgrade() else { return };
                        match event {
                            Ok(RegistryEvent::Applied | RegistryEvent::Connected) => inner.registry_changed(),
                            Ok(RegistryEvent::Presence) => inner.presence_changed(),
                            Ok(RegistryEvent::Liveness) => inner.liveness_changed(),
                            Ok(RegistryEvent::Disconnected) => inner.connectivity_changed(),
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => inner.registry_changed(),
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                        }
                    }
                }
            }
        });
    }
}

/// Minimal standard base64 (chunked uploads / attachment reads).
pub(crate) mod b64 {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    pub(crate) fn encode(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for chunk in bytes.chunks(3) {
            let b = [
                chunk[0],
                *chunk.get(1).unwrap_or(&0),
                *chunk.get(2).unwrap_or(&0),
            ];
            let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
            out.push(ALPHABET[(n >> 18) as usize & 63] as char);
            out.push(ALPHABET[(n >> 12) as usize & 63] as char);
            out.push(if chunk.len() > 1 {
                ALPHABET[(n >> 6) as usize & 63] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                ALPHABET[n as usize & 63] as char
            } else {
                '='
            });
        }
        out
    }

    pub(crate) fn decode(input: &str) -> Option<Vec<u8>> {
        fn value(c: u8) -> Option<u32> {
            Some(match c {
                b'A'..=b'Z' => (c - b'A') as u32,
                b'a'..=b'z' => (c - b'a' + 26) as u32,
                b'0'..=b'9' => (c - b'0' + 52) as u32,
                b'+' | b'-' => 62,
                b'/' | b'_' => 63,
                _ => return None,
            })
        }
        let mut out = Vec::with_capacity(input.len() / 4 * 3);
        let mut buffer = 0u32;
        let mut bits = 0u32;
        for &c in input.as_bytes() {
            if c == b'=' {
                break;
            }
            if c.is_ascii_whitespace() {
                continue;
            }
            buffer = (buffer << 6) | value(c)?;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((buffer >> bits) as u8);
                buffer &= (1 << bits) - 1;
            }
        }
        Some(out)
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn round_trips() {
            for len in 0..20 {
                let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
                assert_eq!(super::decode(&super::encode(&bytes)).unwrap(), bytes);
            }
            assert_eq!(super::encode(b"hello"), "aGVsbG8=");
        }
    }
}

/// One registry save: the doc's pending batch through `save` (the store).
/// A batch that fails to save goes back to the doc, so the next attempt
/// writes the same rows. (Rewriting the store from memory instead would
/// delete every cold chat: their rows are only on disk.)
fn persist_batch(
    workspace: &WorkspaceStore,
    save: impl FnOnce(&PersistBatch) -> std::result::Result<RegistryWrite, StoreError>,
) -> Result<()> {
    let batch = workspace.mutate(|doc| {
        doc.has_persist_work()
            .then(|| doc.take_persist_batch())
            .transpose()
    })?;
    let Some(batch) = batch else {
        return Ok(());
    };
    match save(&batch) {
        Ok(write) => {
            tracing::debug!(
                rows = write.rows,
                bytes = write.bytes,
                replace_all = batch.replace_all,
                "registry: persisted"
            );
            Ok(())
        }
        Err(err) => {
            workspace.mutate(|doc| doc.restore_persist_batch(batch));
            Err(ClientError::Storage(err.to_string()))
        }
    }
}

#[cfg(test)]
mod registry_tests {
    use super::*;
    use crate::workspace::test_support::settled_registry;

    /// The first open after the upgrade turns the JSON snapshot blob into
    /// rows (archived chats cold) and drops the blob; the next open reads
    /// the rows and sees the same workspace.
    #[test]
    fn registry_blob_migrates_to_rows_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let store = DocsStore::open(dir.path()).unwrap();
        let mut original = settled_registry("phone", 50, 20);
        original
            .set_chat_seen("chat-0030", chrono::Utc::now())
            .unwrap(); // a queued op
        let blob = original.to_bytes().unwrap();
        store.save_snapshot(REGISTRY_DOC_ID, &blob).unwrap();
        assert!(store.load_registry().unwrap().is_none());

        let migrated = LiveBackend::load_registry(&store, "phone");
        assert_eq!(migrated.cold_ids().count(), 20);
        assert_eq!(migrated.read_chats().unwrap().len(), 30);
        assert_eq!(migrated.pending_ops_len(), original.pending_ops_len());
        assert_eq!(migrated.cursor(), original.cursor());
        assert!(
            !migrated.has_persist_work(),
            "the migration wrote everything"
        );
        assert!(
            store.load_snapshot(REGISTRY_DOC_ID).unwrap().is_none(),
            "blob dropped"
        );
        assert_eq!(store.registry_row_count().unwrap(), 100);

        let reopened = LiveBackend::load_registry(&store, "phone");
        assert_eq!(reopened.cold_ids().count(), 20);
        assert_eq!(reopened.read_all().unwrap(), migrated.read_all().unwrap());
        assert_eq!(reopened.pending_ops_len(), original.pending_ops_len());

        // Rows per save after the migration: only what changed.
        let mut doc = reopened;
        doc.rename_chat("chat-0040", "Renamed").unwrap();
        let batch = doc.take_persist_batch().unwrap();
        assert!(!batch.replace_all);
        assert!(
            batch.rows.is_empty(),
            "a queued write lives in meta until acked"
        );
        let write = store.save_registry_batch(&batch).unwrap();
        assert_eq!(write.rows, 0);
        assert!(
            write.bytes < blob.len() / 10,
            "meta {} vs blob {}",
            write.bytes,
            blob.len()
        );
    }

    /// A save that fails (disk full, SQLITE_BUSY) is retried as the same
    /// batch. Cold chats' rows are only on disk, so a retry that replaced
    /// the store from memory would delete every archived chat.
    #[test]
    fn a_failed_registry_save_retries_its_batch_and_keeps_cold_chats() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let mut source = settled_registry("phone", 30, 10);
        source.demote_archived();
        source.mark_persist_all();
        store
            .save_registry_batch(&source.take_persist_batch().unwrap())
            .unwrap();
        let load = store.load_registry().unwrap().unwrap();
        let mut doc =
            RegistryDoc::from_stored(&load.meta, &load.warm, load.cold_ids, "phone").unwrap();

        // The server renames a live chat and an archived (cold) one.
        let renamed = |id: &str| {
            let stored = store.load_registry_chat_rows(&[id.to_owned()]).unwrap();
            let mut row = decode_rows(&stored)
                .into_iter()
                .find(|row| row.kind == zeron_doc::KIND_CHATS)
                .unwrap();
            row.fields.insert("title".into(), "Renamed".into());
            row.clocks
                .insert("title".into(), zeron_doc::encode_hlc(9_000_000, 0, "mac"));
            row
        };
        let seq = doc.cursor() + 1;
        assert!(doc.apply_rows(seq, vec![renamed("chat-0020"), renamed("chat-0003")]));
        let workspace = WorkspaceStore::new(doc, Some(store.clone()));

        let failed = persist_batch(&workspace, |_| {
            Err(StoreError::Io(std::io::Error::other("disk full")))
        });
        assert!(failed.is_err());
        assert!(workspace.mutate(|doc| doc.has_persist_work()));
        persist_batch(&workspace, |batch| {
            assert!(!batch.replace_all, "the retry is the failed batch again");
            assert_eq!(batch.rows.len(), 2);
            store.save_registry_batch(batch)
        })
        .unwrap();
        assert!(!workspace.mutate(|doc| doc.has_persist_work()));

        let load = store.load_registry().unwrap().unwrap();
        assert_eq!(load.cold_ids.len(), 10, "archived chats are still stored");
        assert_eq!(store.registry_row_count().unwrap(), 60);
        let title = |id: &str| {
            let stored = store.load_registry_chat_rows(&[id.to_owned()]).unwrap();
            decode_rows(&stored)
                .into_iter()
                .find(|row| row.kind == zeron_doc::KIND_CHATS)
                .and_then(|row| row.fields.get("title").cloned())
        };
        assert_eq!(title("chat-0020"), Some("Renamed".into()));
        assert_eq!(title("chat-0003"), Some("Renamed".into()), "cold update");

        // A failed save of queued local writes alone (meta, no rows) is
        // retried too.
        workspace
            .mutate(|doc| doc.rename_chat("chat-0021", "Mine"))
            .unwrap();
        let failed = persist_batch(&workspace, |_| {
            Err(StoreError::Io(std::io::Error::other("disk full")))
        });
        assert!(failed.is_err());
        let mut retried = false;
        persist_batch(&workspace, |batch| {
            retried = true;
            assert!(!batch.replace_all);
            store.save_registry_batch(batch)
        })
        .unwrap();
        assert!(retried);
        let load = store.load_registry().unwrap().unwrap();
        let reloaded =
            RegistryDoc::from_stored(&load.meta, &load.warm, load.cold_ids, "phone").unwrap();
        assert_eq!(reloaded.pending_ops_len(), 1);
    }
}
