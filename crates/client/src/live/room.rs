//! One chat's chat2 room membership: the viewer sink (remote rows → the
//! session doc), durable local publication (own commands/queue rows → the
//! outbox → the room), debounced incremental persistence, and the join loop
//! that NEVER gives up (the legacy one-shot join left a chat dark until
//! relaunch).
//!
//! Persistence is a snapshot row plus an append-only log of Loro updates
//! (`DocsStore::append_snapshot_update`): while rows stream in, each debounce
//! window writes only the ops since the last write (~100 B per commit) with
//! the cursor as of then, never the multi-MB doc. The log is folded into a
//! fresh snapshot (compaction, one transaction) only when it grows past
//! [`COMPACT_LOG_BYTES`]/[`COMPACT_LOG_ROWS`], or past the smaller idle
//! thresholds on close/eviction/background. Load = snapshot, then the log in
//! order. A kill between appends loses at most one debounce window.
//!
//! Shape follows the engine's `EngineChatSink` / `ChatPersistence`, minus
//! host duties (checkpoint posting, command execution).

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures::future::BoxFuture;
use loro::{ExportMode, VersionVector};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use zeron_doc::SessionDoc;
use zeron_proto::relay_gen::RELAY_ROOM_GEN;
use zeron_sync::chat_client::{ChatTransport, RowImportOutcome};
use zeron_sync::chat_relay::{RelayHandle, RelayImport, RelayPolicy};
use zeron_sync::{
    ChatClient, ChatDocSink, ChatEvent, CheckpointFetcher, DocsStore, SyncError, UrlProvider,
};

use super::urls::PullReader;
use super::{Bearer, JOIN_RETRY_BASE, JOIN_RETRY_CAP, urls};
use crate::lock;

/// chat2 doc epoch stamped on every snapshot (pre-chat2 epochs are ignored).
pub(crate) const CHAT2_DOC_EPOCH: u32 = 2;
/// Debounce for non-urgent writes while rows stream in: everything that
/// lands in the window goes out as one appended update.
const SAVE_INTERVAL: Duration = Duration::from_secs(3);
/// Fold the update log into a fresh snapshot once it holds this much. Both
/// bound the replay on open; the snapshot rewrite they trigger is the only
/// doc-sized write on the streaming path, once per megabyte of deltas.
pub(crate) const COMPACT_LOG_BYTES: u64 = 1024 * 1024;
pub(crate) const COMPACT_LOG_ROWS: u64 = 2048;
/// Lower bar when the room closes, is evicted or the app backgrounds: a
/// log this size is worth folding while nothing is on screen, a few small
/// rows are not (a 5 MB rewrite for 100 B of delta is the thing this module
/// exists to stop).
pub(crate) const IDLE_COMPACT_LOG_BYTES: u64 = 128 * 1024;
pub(crate) const IDLE_COMPACT_LOG_ROWS: u64 = 256;

/// What the store holds for a chat as [`load_local`] found it — the point the
/// [`Persister`] continues from.
#[derive(Clone, Debug, Default)]
pub(crate) struct Persisted {
    /// Oplog version on disk (snapshot plus logged updates).
    pub vv: VersionVector,
    /// Verified chat2 cursor on disk (0 when unverified or absent).
    pub cursor: u64,
    /// A verified epoch-2 snapshot row imported cleanly, so updates can be
    /// appended to it. Otherwise the first write is a fresh snapshot.
    pub has_base: bool,
    pub log_rows: u64,
    pub log_bytes: u64,
}

/// Loaded local state for a chat (instant open).
pub(crate) struct LocalDoc {
    pub doc: SessionDoc,
    pub persisted: Persisted,
    /// A snapshot or outbox existed — content is on screen immediately.
    pub had_content: bool,
    /// Newest journal row replayed here: the next save covers it.
    pub journaled: i64,
}

/// The journal key for relayed updates that arrived ahead of their history (the
/// engine uses the same key).
pub(crate) fn parked_inbox(chat_id: &str) -> String {
    format!("{chat_id}#parked")
}

/// Restore a chat doc from disk: the chat2 snapshot (epoch ≥ 2 only — a
/// retired s2 lineage is never imported), the incremental updates logged on
/// top of it, any unacknowledged own writes, and what came by relay since the
/// last save, which nothing on the edge can give back.
pub(crate) fn load_local(store: &DocsStore, chat_id: &str) -> LocalDoc {
    let raw = loro::LoroDoc::new();
    let mut persisted = Persisted::default();
    let mut had_content = false;
    match store.load_snapshot_with_cursor(chat_id) {
        Ok(Some((bytes, stored_cursor, epoch))) if epoch >= CHAT2_DOC_EPOCH => {
            match raw.import(&bytes) {
                Ok(_) => {
                    had_content = true;
                    let verified = store.snapshot_cursor_verified(chat_id).unwrap_or(false);
                    if verified {
                        persisted.cursor = stored_cursor;
                        persisted.has_base = true;
                    }
                    // The log was appended by the persister on top of a
                    // verified snapshot; its cursors supersede the row's.
                    match store.load_snapshot_updates(chat_id) {
                        Ok(updates) => {
                            for update in updates {
                                persisted.log_rows += 1;
                                persisted.log_bytes += update.bytes.len() as u64;
                                if !update.bytes.is_empty()
                                    && let Err(err) = raw.import(&update.bytes)
                                {
                                    // Stop at the first bad row: the cursor
                                    // stays at content we hold, and the next
                                    // write is a fresh snapshot (clearing the
                                    // log) rather than more rows on top of it.
                                    tracing::warn!(chat = %chat_id, error = %err, "logged chat update unreadable; recompacting");
                                    persisted.has_base = false;
                                    break;
                                }
                                if verified {
                                    persisted.cursor = update.cursor;
                                }
                            }
                        }
                        Err(err) => {
                            tracing::warn!(chat = %chat_id, error = %err, "chat update log load failed")
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(chat = %chat_id, error = %err, "chat snapshot unreadable; starting fresh")
                }
            }
        }
        Ok(_) => {}
        Err(err) => tracing::warn!(chat = %chat_id, error = %err, "chat snapshot load failed"),
    }
    persisted.vv = raw.oplog_vv();
    if let Ok(pending) = store.pending_chat_updates(chat_id) {
        for (_, bytes) in pending {
            if raw.import(&bytes).is_ok() {
                had_content = true;
            }
        }
    }
    let mut journaled = 0;
    match store.pending_chat_inbox(chat_id) {
        Ok((received, newest)) => {
            journaled = newest;
            for bytes in received {
                match raw.import(&bytes) {
                    Ok(_) => had_content = true,
                    Err(err) => {
                        tracing::warn!(chat = %chat_id, error = %err, "couldn't replay a kept relay update")
                    }
                }
            }
        }
        Err(err) => tracing::warn!(chat = %chat_id, error = %err, "relay journal load failed"),
    }
    // Updates that came ahead of their history. Once all are in, none is needed again.
    let parked_key = parked_inbox(chat_id);
    if let Ok((parked, newest)) = store.pending_chat_inbox(&parked_key)
        && !parked.is_empty()
    {
        let mut waiting = false;
        for bytes in &parked {
            match raw.import(bytes) {
                Ok(status) => waiting |= status.pending.is_some(),
                Err(err) => tracing::warn!(chat = %chat_id, error = %err, "couldn't replay a parked relay update"),
            }
        }
        if !waiting {
            let _ = store.retire_chat_inbox(&parked_key, newest);
        }
    }
    LocalDoc {
        doc: SessionDoc::from_doc(raw),
        persisted,
        had_content,
        journaled,
    }
}

/// Where the last write left the store (guarded by the write lock).
struct Saved {
    vv: VersionVector,
    cursor: u64,
    has_base: bool,
    log_rows: u64,
    log_bytes: u64,
}

/// Debounced incremental writer: appends `export(updates(since saved))` +
/// the cursor sampled before it, in one transaction; compacts rarely (see
/// the module docs). Nothing is written when neither doc nor cursor moved.
pub(crate) struct Persister {
    doc: Weak<SessionDoc>,
    store: Arc<DocsStore>,
    chat_id: String,
    cursor: AtomicU64,
    generation: AtomicU64,
    saved: AtomicU64,
    urgent: AtomicBool,
    write: Mutex<Saved>,
    wake: Arc<Notify>,
    /// Compactions performed (tests / diagnostics).
    compactions: AtomicU64,
    /// Newest row in the relay journal, and how far a save has retired it. A row is
    /// journaled after its import, so an export begun once it's noted holds it.
    journaled: AtomicI64,
    retired: AtomicI64,
}

impl Persister {
    pub(crate) fn new(
        doc: &Arc<SessionDoc>,
        store: Arc<DocsStore>,
        chat_id: &str,
        persisted: Persisted,
    ) -> Arc<Self> {
        Arc::new(Self {
            doc: Arc::downgrade(doc),
            store,
            chat_id: chat_id.to_owned(),
            cursor: AtomicU64::new(persisted.cursor),
            generation: AtomicU64::new(0),
            saved: AtomicU64::new(0),
            urgent: AtomicBool::new(false),
            write: Mutex::new(Saved {
                vv: persisted.vv,
                cursor: persisted.cursor,
                has_base: persisted.has_base,
                log_rows: persisted.log_rows,
                log_bytes: persisted.log_bytes,
            }),
            wake: Arc::new(Notify::new()),
            compactions: AtomicU64::new(0),
            journaled: AtomicI64::new(0),
            retired: AtomicI64::new(0),
        })
    }

    /// A journal row that the next save covers.
    pub(crate) fn note_journaled(&self, ordinal: i64) {
        self.journaled.fetch_max(ordinal, Ordering::AcqRel);
    }

    pub(crate) fn start(self: &Arc<Self>, cancel: CancellationToken) {
        let weak = Arc::downgrade(self);
        let wake = self.wake.clone();
        crate::runtime::shared().spawn(async move {
            loop {
                let notified = wake.notified();
                tokio::select! {
                    _ = cancel.cancelled() => {
                        if let Some(this) = weak.upgrade() {
                            let _ = tokio::task::spawn_blocking(move || this.settle()).await;
                        }
                        return;
                    }
                    _ = notified => {}
                }
                let Some(this) = weak.upgrade() else { return };
                if !this.urgent.swap(false, Ordering::AcqRel) {
                    drop(this);
                    tokio::time::sleep(SAVE_INTERVAL).await;
                    let Some(again) = weak.upgrade() else { return };
                    let _ = tokio::task::spawn_blocking(move || again.flush()).await;
                } else {
                    let _ = tokio::task::spawn_blocking(move || this.flush()).await;
                }
            }
        });
    }

    pub(crate) fn cursor(&self) -> u64 {
        self.cursor.load(Ordering::Acquire)
    }

    /// A verified snapshot is on disk, so the cursor means something and
    /// updates can be appended to it.
    pub(crate) fn has_base(&self) -> bool {
        lock(&self.write).has_base
    }

    pub(crate) fn applied(&self, cursor: u64, urgent: bool) {
        self.cursor.fetch_max(cursor, Ordering::AcqRel);
        self.dirty(urgent);
    }

    pub(crate) fn reset_cursor(&self, cursor: u64) {
        self.cursor.store(cursor, Ordering::Release);
        self.dirty(true);
    }

    pub(crate) fn dirty(&self, urgent: bool) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        if urgent {
            self.urgent.store(true, Ordering::Release);
        }
        self.wake.notify_one();
    }

    /// Write the delta since the last save, if anything changed (blocking
    /// I/O). Compacts only past [`COMPACT_LOG_BYTES`]/[`COMPACT_LOG_ROWS`].
    pub(crate) fn flush(&self) {
        self.write(false);
    }

    /// Close/eviction/background: flush, and fold a log past the idle
    /// thresholds into a snapshot while nothing is on screen.
    pub(crate) fn settle(&self) {
        self.write(true);
    }

    #[cfg(test)]
    pub(crate) fn compactions(&self) -> u64 {
        self.compactions.load(Ordering::Acquire)
    }

    fn write(&self, settling: bool) {
        let mut saved = lock(&self.write);
        let generation = self.generation.load(Ordering::Acquire);
        // Idle fold: a log past the idle bar is worth a snapshot even when
        // nothing new arrived since the last append.
        let idle_fold = settling
            && saved.has_base
            && (saved.log_rows >= IDLE_COMPACT_LOG_ROWS
                || saved.log_bytes >= IDLE_COMPACT_LOG_BYTES);
        if generation == self.saved.load(Ordering::Acquire) && !idle_fold {
            return;
        }
        let Some(doc) = self.doc.upgrade() else {
            return;
        };
        // Cursor and version are sampled BEFORE the export: ops that land in
        // between go out now and again next time (a Loro re-import is a
        // no-op), never get skipped.
        let cursor = self.cursor();
        // Before the export: only what's noted by now is certainly in it.
        let journaled = self.journaled.load(Ordering::Acquire);
        let vv = doc.doc().oplog_vv();
        let doc_changed = vv != saved.vv;
        let cursor_changed = cursor != saved.cursor;
        if !doc_changed && !cursor_changed && !idle_fold {
            // Spurious wake (a duplicate row, a no-op import): nothing to write.
            self.saved.store(generation, Ordering::Release);
            return;
        }
        let delta = if saved.has_base && doc_changed {
            match doc.doc().export(ExportMode::updates(&saved.vv)) {
                Ok(bytes) => bytes,
                Err(err) => {
                    tracing::warn!(chat = %self.chat_id, error = %err, "chat update export failed");
                    return;
                }
            }
        } else {
            Vec::new()
        };
        let log_rows = saved.log_rows + u64::from(doc_changed || cursor_changed);
        let log_bytes = saved.log_bytes + delta.len() as u64;
        let compact = !saved.has_base
            || log_rows > COMPACT_LOG_ROWS
            || log_bytes > COMPACT_LOG_BYTES
            || (settling
                && (log_rows >= IDLE_COMPACT_LOG_ROWS || log_bytes >= IDLE_COMPACT_LOG_BYTES));
        if compact {
            let bytes = match doc.export_snapshot() {
                Ok(bytes) => bytes,
                Err(err) => {
                    tracing::warn!(chat = %self.chat_id, error = %err, "chat snapshot export failed");
                    return;
                }
            };
            match self.store.save_verified_snapshot_with_cursor(
                &self.chat_id,
                &bytes,
                cursor,
                CHAT2_DOC_EPOCH,
            ) {
                Ok(()) => {
                    *saved = Saved {
                        vv,
                        cursor,
                        has_base: true,
                        log_rows: 0,
                        log_bytes: 0,
                    };
                    self.compactions.fetch_add(1, Ordering::AcqRel);
                    self.saved.store(generation, Ordering::Release);
                    self.retire_journal(journaled);
                }
                Err(err) => {
                    tracing::warn!(chat = %self.chat_id, error = %err, "chat snapshot save failed")
                }
            }
            return;
        }
        match self
            .store
            .append_snapshot_update(&self.chat_id, &delta, cursor)
        {
            Ok(()) => {
                saved.vv = vv;
                saved.cursor = cursor;
                saved.log_rows = log_rows;
                saved.log_bytes = log_bytes;
                self.saved.store(generation, Ordering::Release);
                self.retire_journal(journaled);
            }
            Err(err) => {
                tracing::warn!(chat = %self.chat_id, error = %err, "chat update append failed; next write snapshots");
                // Whatever is on disk is no longer a base we can trust to
                // append to (e.g. the row vanished); rebuild it next time.
                saved.has_base = false;
            }
        }
    }

    /// The relay journal up to `journaled` is in what was just saved.
    fn retire_journal(&self, journaled: i64) {
        if journaled <= self.retired.load(Ordering::Acquire) {
            return;
        }
        match self.store.retire_chat_inbox(&self.chat_id, journaled) {
            Ok(()) => self.retired.store(journaled, Ordering::Release),
            Err(err) => {
                tracing::warn!(chat = %self.chat_id, error = %err, "relay journal retirement failed")
            }
        }
    }
}

/// What the room's relay task needs to know, kept current as the chat's row, its
/// host and this screen change. A phone has no direct link to the host: the room
/// carries everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RelayRoute {
    pub generation: u32,
    pub host: String,
    /// The host's device row says it can read the queue. A host back on an older
    /// build keeps the generation it wrote, but this goes false.
    pub host_reads_queue: bool,
    pub on_screen: bool,
    pub host_online: bool,
}

/// How long a chat on screen waits on its host before reading a deferred checkpoint.
const DEFER_PATIENCE: Duration = Duration::from_secs(8);

/// Remote bytes → the session doc; outbox hooks → the docs store.
pub(crate) struct ViewerSink {
    pub(crate) doc: Weak<SessionDoc>,
    pub(crate) store: Arc<DocsStore>,
    pub(crate) chat_id: String,
    pub(crate) persister: Arc<Persister>,
    /// Coalesced "the doc changed remotely" wake (republish).
    pub(crate) on_applied: Arc<dyn Fn() + Send + Sync>,
    /// Relay layer on for this client: the relay hooks below answer for real.
    pub(crate) relay: bool,
    /// May a checkpoint wait for the host? Set from the [`RelayRoute`].
    pub(crate) defer_checkpoint: Arc<AtomicBool>,
}

impl ViewerSink {
    fn import(&self, bytes: &[u8], cursor: u64, urgent: bool) -> RowImportOutcome {
        let Some(doc) = self.doc.upgrade() else {
            return RowImportOutcome::Applied;
        };
        match doc.import(bytes) {
            Ok(status) if status.pending.is_some() => RowImportOutcome::PendingDependencies,
            Ok(_) => {
                self.persister.applied(cursor, urgent);
                (self.on_applied)();
                RowImportOutcome::Applied
            }
            Err(err) => {
                // A poison row must not wedge the room: skip it, keep going.
                tracing::warn!(chat = %self.chat_id, error = %err, "chat row import failed; skipping");
                self.persister.applied(cursor, urgent);
                RowImportOutcome::Applied
            }
        }
    }
}

impl ChatDocSink for ViewerSink {
    fn cursor_is_verified(&self) -> bool {
        self.store
            .snapshot_cursor_verified(&self.chat_id)
            .unwrap_or(false)
    }

    fn reset_cursor(&self, cursor: u64) {
        self.persister.reset_cursor(cursor);
    }

    fn pending_updates(&self) -> Result<Vec<(String, Vec<u8>)>, String> {
        let rejected: std::collections::HashSet<String> = self
            .store
            .rejected_chat_updates(&self.chat_id)
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        Ok(self
            .store
            .pending_chat_updates(&self.chat_id)
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|(id, bytes)| {
                !rejected.contains(id) && bytes.len() <= zeron_sync::chat_client::MAX_PUSH_BYTES
            })
            .collect())
    }

    fn persist_update(&self, batch_id: &str, bytes: &[u8]) -> Result<(), String> {
        self.store
            .enqueue_chat_update(&self.chat_id, batch_id, bytes)
            .map_err(|e| e.to_string())
    }

    fn acknowledge_update(&self, batch_id: &str) -> Result<(), String> {
        // The outbox row is this send's only local copy until a save holds it. A
        // kill right after the ack would otherwise lose it from the phone's own
        // transcript, and offline there's nowhere to read it back from. So the row
        // goes only after a save, and both happen off this call: it runs under the
        // chat client's lock, and an export can commit a pending transaction whose
        // local-update hook queues a push, which takes that lock again. Until then
        // the row stays, and a restart sends it again, which the room dedupes.
        let persister = self.persister.clone();
        let store = self.store.clone();
        let chat_id = self.chat_id.clone();
        let batch_id = batch_id.to_owned();
        crate::runtime::shared().spawn_blocking(move || {
            persister.flush();
            if let Err(err) = store.acknowledge_chat_update(&chat_id, &batch_id) {
                tracing::warn!(chat = %chat_id, error = %err, "outbox retirement failed");
            }
        });
        Ok(())
    }

    fn reject_update(&self, batch_id: &str) -> Result<(), String> {
        self.store
            .reject_chat_update(&self.chat_id, batch_id)
            .map_err(|e| e.to_string())
    }

    fn apply_row(&self, bytes: &[u8], cursor: u64) -> RowImportOutcome {
        self.import(bytes, cursor, false)
    }

    fn apply_checkpoint(&self, bytes: &[u8], cursor: u64) -> Result<(), String> {
        match self.import(bytes, cursor, true) {
            RowImportOutcome::Applied => Ok(()),
            RowImportOutcome::PendingDependencies => {
                Err("checkpoint is missing causal dependencies".into())
            }
        }
    }

    fn contains_frontier(&self, frontier: &[u8]) -> bool {
        let Some(doc) = self.doc.upgrade() else {
            return false;
        };
        // An undecodable or EMPTY frontier is "not contained": fetch the
        // checkpoint (an empty-VV shortcut once left readers blank).
        match VersionVector::decode(frontier) {
            Ok(vv) if !vv.is_empty() => doc.doc().oplog_vv().includes_vv(&vv),
            _ => false,
        }
    }

    fn advance_cursor(&self, cursor: u64) {
        self.persister.applied(cursor, true);
    }

    fn relay_version(&self) -> Option<Vec<u8>> {
        if !self.relay {
            return None;
        }
        Some(self.doc.upgrade()?.doc().oplog_vv().encode())
    }

    fn relay_lacks(&self, version: &[u8]) -> bool {
        let (Some(doc), Ok(vv)) = (self.doc.upgrade(), VersionVector::decode(version)) else {
            return false;
        };
        !doc.doc().oplog_vv().includes_vv(&vv)
    }

    fn relay_behind(&self, version: &[u8]) -> bool {
        let (Some(doc), Ok(vv)) = (self.doc.upgrade(), VersionVector::decode(version)) else {
            return false;
        };
        !vv.includes_vv(&doc.doc().oplog_vv())
    }

    fn relay_export(&self, since: &[u8]) -> Option<Vec<u8>> {
        let doc = self.doc.upgrade()?;
        let vv = VersionVector::decode(since).ok()?;
        if vv.includes_vv(&doc.doc().oplog_vv()) {
            return Some(Vec::new());
        }
        // (Through the doc's change lock: an export commits what's pending,
        // and that commit's events must be delivered under it.)
        doc.export(loro::ExportMode::updates(&vv)).ok()
    }

    /// As with a stored row, except that nothing on the edge can give this back: it
    /// goes in the journal until a save covers it. Only what moved the doc, so a
    /// repeat delivery writes nothing.
    fn relay_import(&self, bytes: &[u8], history: bool) -> RelayImport {
        // Gone: nothing took it in, so it mustn't count as read.
        let Some(doc) = self.doc.upgrade() else {
            return RelayImport::Unreadable;
        };
        let before = doc.doc().oplog_vv();
        let status = match doc.import(bytes) {
            Ok(status) => status,
            Err(err) => {
                tracing::warn!(chat = %self.chat_id, error = %err, "relay import failed");
                return RelayImport::Unreadable;
            }
        };
        if status.pending.is_some() {
            // Held in memory until its history arrives, and a save doesn't hold it:
            // kept apart from the journal a save retires, and replayed on load.
            if let Err(err) = self.store.journal_chat_inbox(&parked_inbox(&self.chat_id), bytes) {
                tracing::warn!(chat = %self.chat_id, error = %err, "parked relay journal write failed")
            }
        } else if doc.doc().oplog_vv() != before {
            match self.store.journal_chat_inbox(&self.chat_id, bytes) {
                Ok(ordinal) => self.persister.note_journaled(ordinal),
                Err(err) => {
                    tracing::warn!(chat = %self.chat_id, error = %err, "relay journal write failed")
                }
            }
        }
        // A catch-up can be the whole chat: save it now, not in a second.
        if doc.doc().oplog_vv() != before {
            self.persister.dirty(history);
            (self.on_applied)();
        }
        if status.pending.is_some() {
            RelayImport::Parked
        } else {
            RelayImport::Applied
        }
    }

    fn relay_durable(&self) -> bool {
        true
    }

    fn relay_defer_checkpoint(&self) -> bool {
        // A doc with nothing in it has nothing to show meanwhile, so it reads.
        self.defer_checkpoint.load(Ordering::Acquire)
            && self.doc.upgrade().is_some_and(|doc| !doc.doc().oplog_vv().is_empty())
    }
}

/// Fresh `?token=` per dial.
pub(crate) struct ChatUrl {
    pub(crate) bearer: Bearer,
    pub(crate) edge: String,
    pub(crate) chat_id: String,
    pub(crate) device_id: String,
    /// Read per dial: a chat can move to another host.
    pub(crate) host: Arc<Mutex<String>>,
}

impl UrlProvider for ChatUrl {
    fn url(&self) -> BoxFuture<'static, Result<String, SyncError>> {
        let bearer = self.bearer.clone();
        let host = lock(&self.host).clone();
        let (edge, chat, device) = (
            self.edge.clone(),
            self.chat_id.clone(),
            self.device_id.clone(),
        );
        Box::pin(async move {
            let token = bearer.get().await?;
            Ok(format!(
                "{}&hostDevice={}",
                urls::chat_ws(&edge, &chat, &token, &device),
                urls::encode(&host)
            ))
        })
    }
}

/// `GET /chat2/{id}/checkpoint` with Range resume (engine
/// `EdgeCheckpointFetcher`), plus the HTTPS rows pull/push transport.
pub(crate) struct ChatHttp {
    pub(crate) bearer: Bearer,
    pub(crate) edge: String,
    pub(crate) chat_id: String,
    pub(crate) device_id: String,
    pub(crate) host: Arc<Mutex<String>>,
    /// This client runs the relay layer: its pull isn't an old reader's.
    pub(crate) relay: bool,
}

fn http_err(err: reqwest::Error) -> SyncError {
    SyncError::WebSocket(err.to_string())
}

impl CheckpointFetcher for ChatHttp {
    fn fetch(&self) -> BoxFuture<'static, Result<Vec<u8>, SyncError>> {
        let bearer = self.bearer.clone();
        let url = urls::chat_checkpoint(&self.edge, &self.chat_id);
        Box::pin(async move {
            let mut got: Vec<u8> = Vec::new();
            let mut seen_seq: Option<String> = None;
            let mut last_failure = None;
            for _attempt in 0..4 {
                let _permit = zeron_sync::budget::shared()
                    .http(zeron_sync::budget::Priority::Interactive)
                    .await?;
                let token = bearer.get().await?;
                let mut request = crate::auth::http()
                    .get(&url)
                    .bearer_auth(&token)
                    .timeout(Duration::from_secs(300));
                if !got.is_empty() {
                    request = request.header("range", format!("bytes={}-", got.len()));
                }
                let response = match request.send().await {
                    Ok(response) => response,
                    Err(err) => {
                        last_failure = Some(err.to_string());
                        continue;
                    }
                };
                let seq = response
                    .headers()
                    .get("x-chat2-checkpoint-seq")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                if seq.is_some() && seen_seq.is_some() && seq != seen_seq {
                    // A new checkpoint committed between attempts: restart.
                    got.clear();
                    seen_seq = seq;
                    continue;
                }
                if seq.is_some() {
                    seen_seq = seq;
                }
                match response.status().as_u16() {
                    200 => got.clear(),
                    206 => {}
                    404 => return Err(SyncError::Protocol("no checkpoint".into())),
                    code => return Err(SyncError::Protocol(format!("checkpoint HTTP {code}"))),
                }
                let mut response = response;
                loop {
                    match response.chunk().await {
                        Ok(Some(chunk)) => got.extend_from_slice(&chunk),
                        Ok(None) => return Ok(got),
                        Err(err) => {
                            last_failure = Some(err.to_string());
                            break;
                        }
                    }
                }
            }
            Err(SyncError::Protocol(format!(
                "checkpoint fetch exhausted resume attempts: {}",
                last_failure.unwrap_or_default()
            )))
        })
    }
}

impl ChatHttp {
    /// `GET /chat2/{id}/rows?after=` at `priority`: the raw length-prefixed
    /// frame body (state, rows, rowsDone).
    pub(crate) fn fetch_rows_with(
        &self,
        after: u64,
        priority: zeron_sync::budget::Priority,
    ) -> BoxFuture<'static, Result<Vec<u8>, SyncError>> {
        let reader = if self.relay { PullReader::Relay } else { PullReader::Stored };
        self.pull(after, reader, priority)
    }

    fn pull(
        &self,
        after: u64,
        reader: PullReader,
        priority: zeron_sync::budget::Priority,
    ) -> BoxFuture<'static, Result<Vec<u8>, SyncError>> {
        let bearer = self.bearer.clone();
        let url = urls::chat_rows(&self.edge, &self.chat_id, after, &self.device_id, reader);
        Box::pin(async move {
            let _permit = zeron_sync::budget::shared().http(priority).await?;
            let token = bearer.get().await?;
            let response = crate::auth::http()
                .get(url)
                .bearer_auth(token)
                .timeout(Duration::from_secs(120))
                .send()
                .await
                .map_err(http_err)?;
            if !response.status().is_success() {
                return Err(SyncError::Protocol(format!(
                    "chat pull http {}",
                    response.status()
                )));
            }
            Ok(response.bytes().await.map_err(http_err)?.to_vec())
        })
    }
}

impl ChatTransport for ChatHttp {
    fn fetch_rows(&self, after: u64) -> BoxFuture<'static, Result<Vec<u8>, SyncError>> {
        self.fetch_rows_with(after, zeron_sync::budget::Priority::Interactive)
    }

    fn fetch_rows_fallback(&self, after: u64) -> BoxFuture<'static, Result<Vec<u8>, SyncError>> {
        let reader = if self.relay { PullReader::Socketless } else { PullReader::Stored };
        self.pull(after, reader, zeron_sync::budget::Priority::Interactive)
    }

    fn push(
        &self,
        batch_id: String,
        bytes: Vec<u8>,
    ) -> BoxFuture<'static, Result<String, SyncError>> {
        let bearer = self.bearer.clone();
        let url = format!(
            "{}&hostDevice={}",
            urls::chat_push(&self.edge, &self.chat_id, &batch_id, &self.device_id),
            urls::encode(&lock(&self.host))
        );
        Box::pin(async move {
            let _permit = zeron_sync::budget::shared()
                .http(zeron_sync::budget::Priority::Interactive)
                .await?;
            let token = bearer.get().await?;
            let response = crate::auth::http()
                .post(url)
                .bearer_auth(token)
                .body(bytes)
                .send()
                .await
                .map_err(http_err)?;
            if !response.status().is_success() {
                return Err(SyncError::Protocol(format!(
                    "chat push http {}",
                    response.status()
                )));
            }
            response.text().await.map_err(http_err)
        })
    }
}

/// Room connection posture (feeds connectivity + the composer strip).
#[derive(Default)]
pub(crate) struct RoomStatus {
    pub connected: AtomicBool,
    /// A server state has been applied at least once (hydration).
    pub caught_up: AtomicBool,
    /// Next scheduled join attempt while the first join keeps failing.
    pub retry_at_ms: AtomicI64,
    pub last_failure: Mutex<Option<String>>,
}

impl RoomRelay {
    fn apply_route(&self, route: &RelayRoute) {
        // This runs every second: an unchanged route mustn't wake the relay task.
        if lock(&self.applied).as_ref() == Some(route) {
            return;
        }
        *lock(&self.applied) = Some(route.clone());
        let relayed = route.generation >= RELAY_ROOM_GEN;
        self.relayed.store(relayed, Ordering::Release);
        *lock(&self.host) = route.host.clone();
        self.handle.set_host(Some(route.host.clone()));
        // Never the host here: a phone doesn't confirm the queue or relay its own.
        self.handle.set_hello(relayed, false);
        self.handle.set_queue_pushes(relayed && route.host_reads_queue);
        // Off screen it waits for as long as it likes: nobody's looking. On screen,
        // only while the host can answer.
        self.defer_checkpoint
            .store(relayed && (!route.on_screen || route.host_online), Ordering::Release);
    }
}

/// One live chat room. Dropping it stops the client and flushes the doc.
pub(crate) struct Room {
    pub(crate) chat_id: String,
    slot: Arc<Mutex<Slot>>,
    pub(crate) status: Arc<RoomStatus>,
    pub(crate) persister: Arc<Persister>,
    cancel: CancellationToken,
    /// The relay layer's state. None: this client doesn't run it.
    relay: Option<RoomRelay>,
}

struct RoomRelay {
    handle: RelayHandle,
    host: Arc<Mutex<String>>,
    /// The chat is on the relay generation: a local commit's follow-up announces go
    /// out. Stored chats pay for none of it.
    relayed: Arc<AtomicBool>,
    defer_checkpoint: Arc<AtomicBool>,
    /// Since when a chat on screen has been waiting with its checkpoint deferred.
    deferred_since: Mutex<Option<std::time::Instant>>,
    applied: Mutex<Option<RelayRoute>>,
}

#[derive(Default)]
struct Slot {
    client: Option<ChatClient>,
    /// Own updates published before the client existed (durable in the
    /// store's outbox too; handed to the client on join — duplicates are
    /// idempotent: batch-id dedupe + Loro re-import no-op).
    unsent: Vec<(String, Vec<u8>)>,
    /// The store's outbox held rows for this chat when the room started
    /// (a send from before a restart, or before this room opened). Counts
    /// as pending until the client exists — it loads that outbox itself and
    /// is authoritative after.
    durable_pending: bool,
    /// No live relays wanted ([`Room::set_attached`]); applied on join too.
    detached: bool,
}

pub(crate) struct RoomDeps {
    pub bearer: Bearer,
    pub edge: String,
    pub device_id: String,
    pub store: Arc<DocsStore>,
    /// Remote change landed (schedule a coalesced session refresh).
    pub on_applied: Arc<dyn Fn() + Send + Sync>,
    /// Connection posture changed (connectivity recompute).
    pub on_status: Arc<dyn Fn() + Send + Sync>,
    /// The client's lifetime: sign-out stops the room even while a view
    /// still holds its session.
    pub cancel: CancellationToken,
    /// This client runs the relay layer.
    pub relay_layer: bool,
    /// The chat as this device knows it right now.
    pub route: RelayRoute,
    /// Newest relay journal row [`load_local`] replayed.
    pub journaled: i64,
    /// Holds the first join until the platform has said whether there's a network.
    pub path: super::path_gate::PathGate,
}

impl Room {
    /// Join the room and push what the outbox holds. `persister` is the
    /// session's (already started): it outlives the room, so a room reopened
    /// after a close resumes from the cursor the last one reached. Own
    /// writes reach the room through [`Room::publish`]; the session journals
    /// them to the store's outbox first, whether or not a room exists.
    pub(crate) fn start(
        doc: &Arc<SessionDoc>,
        chat_id: &str,
        persister: Arc<Persister>,
        deps: RoomDeps,
    ) -> Arc<Self> {
        let cancel = deps.cancel.child_token();
        if deps.journaled > 0 {
            // Replayed at load: the next save holds it, and only then does it go.
            persister.note_journaled(deps.journaled);
            persister.dirty(false);
        }
        let slot = Arc::new(Mutex::new(Slot {
            durable_pending: deps
                .store
                .has_pending_chat_updates(chat_id)
                .unwrap_or(false),
            ..Slot::default()
        }));
        let sink = Arc::new(ViewerSink {
            doc: Arc::downgrade(doc),
            store: deps.store.clone(),
            chat_id: chat_id.to_owned(),
            persister: persister.clone(),
            on_applied: deps.on_applied.clone(),
            relay: deps.relay_layer,
            defer_checkpoint: Arc::new(AtomicBool::new(false)),
        });
        let relay = deps.relay_layer.then(|| {
            // Calls arrive from platform threads, and this spawns its task.
            let _runtime = crate::runtime::handle().enter();
            let handle = RelayHandle::spawn(&deps.device_id, sink.clone(), RelayPolicy::default());
            handle.set_serve_host_only(true);
            let host = Arc::new(Mutex::new(deps.route.host.clone()));
            RoomRelay {
                handle,
                host,
                relayed: Arc::new(AtomicBool::new(false)),
                defer_checkpoint: sink.defer_checkpoint.clone(),
                deferred_since: Mutex::new(None),
                applied: Mutex::new(None),
            }
        });
        if let Some(relay) = &relay {
            // Before the first dial and pull, which read all of this.
            relay.apply_route(&deps.route);
        }
        // Without the layer, the hint is still what the join and pushes carry.
        let host = relay
            .as_ref()
            .map_or_else(|| Arc::new(Mutex::new(deps.route.host.clone())), |r| r.host.clone());

        let room = Arc::new(Self {
            chat_id: chat_id.to_owned(),
            slot,
            status: Arc::new(RoomStatus::default()),
            persister,
            cancel,
            relay,
        });
        room.spawn_join(sink, host, deps);
        room
    }

    /// An own update the session has already journaled to the outbox: hand
    /// it to the live client, or hold it for the join (the client loads the
    /// outbox when it is built; a batch it already has is deduped by id).
    pub(crate) fn publish(&self, batch_id: String, bytes: Vec<u8>) {
        // The durable copy is what counts: the relay only schedules the
        // follow-up announce that lets the host check it has everything.
        let announce = self
            .relay
            .as_ref()
            .filter(|relay| relay.relayed.load(Ordering::Acquire))
            .map(|relay| (relay.handle.clone(), bytes.clone()));
        let mut slot = lock(&self.slot);
        match &slot.client {
            Some(client) => client.enqueue_batch(batch_id, bytes),
            None => slot.unsent.push((batch_id, bytes)),
        }
        if let Some((relay, bytes)) = announce {
            relay.local_update(bytes, false);
        }
    }

    /// The chat, its host or this screen changed.
    pub(crate) fn set_route(&self, route: &RelayRoute) {
        let Some(relay) = &self.relay else { return };
        relay.apply_route(route);
        let guard = lock(&self.slot);
        let Some(client) = guard.client.as_ref() else { return };
        let mut since = lock(&relay.deferred_since);
        if route.on_screen && client.checkpoint_deferred() {
            let at = *since.get_or_insert_with(std::time::Instant::now);
            // The host isn't coming, or hasn't come through: only the room can help.
            if !route.host_online || at.elapsed() >= DEFER_PATIENCE {
                client.read_deferred_checkpoint();
                *since = None;
            }
        } else {
            *since = None;
        }
    }

    fn spawn_join(self: &Arc<Self>, sink: Arc<ViewerSink>, host: Arc<Mutex<String>>, deps: RoomDeps) {
        let url: Arc<dyn UrlProvider> = Arc::new(ChatUrl {
            bearer: deps.bearer.clone(),
            edge: deps.edge.clone(),
            chat_id: self.chat_id.clone(),
            device_id: deps.device_id.clone(),
            host: host.clone(),
        });
        let http = Arc::new(ChatHttp {
            bearer: deps.bearer.clone(),
            edge: deps.edge.clone(),
            chat_id: self.chat_id.clone(),
            device_id: deps.device_id.clone(),
            host,
            relay: deps.relay_layer,
        });
        let relay = self.relay.as_ref().map(|relay| relay.handle.clone());
        let weak = Arc::downgrade(self);
        let cancel = self.cancel.clone();
        let device_id = deps.device_id.clone();
        let on_status = deps.on_status.clone();
        let on_applied = deps.on_applied.clone();
        let path = deps.path.clone();
        crate::runtime::shared().spawn(async move {
            let mut backoff = JOIN_RETRY_BASE;
            let client = loop {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = path.ready() => {}
                }
                let Some(room) = weak.upgrade() else { return };
                let cursor = room.persister.cursor();
                let status = room.status.clone();
                drop(room);
                let attempt = ChatClient::connect_via_relay(
                    url.clone(),
                    sink.clone(),
                    http.clone(),
                    &device_id,
                    cursor,
                    http.clone(),
                    relay.clone(),
                );
                let result = tokio::select! {
                    _ = cancel.cancelled() => return,
                    result = tokio::time::timeout(Duration::from_secs(60), attempt) => result,
                };
                match result {
                    Ok(Ok(client)) => {
                        status.retry_at_ms.store(0, Ordering::Release);
                        break client;
                    }
                    Ok(Err(err)) => *lock(&status.last_failure) = Some(err.to_string()),
                    Err(_) => *lock(&status.last_failure) = Some("join timed out".into()),
                }
                status.retry_at_ms.store(
                    crate::now_ms() + backoff.as_millis() as i64,
                    Ordering::Release,
                );
                on_status();
                if !super::wait_backoff(&cancel, backoff).await {
                    return;
                }
                backoff = (backoff * 2).min(JOIN_RETRY_CAP);
            };
            let mut events = client.events();
            {
                let Some(room) = weak.upgrade() else { return };
                let mut slot = lock(&room.slot);
                for (batch_id, bytes) in std::mem::take(&mut slot.unsent) {
                    client.enqueue_batch(batch_id, bytes);
                }
                if slot.detached {
                    client.set_attached(false);
                }
                slot.client = Some(client);
            }
            on_status();
            loop {
                let event = tokio::select! {
                    _ = cancel.cancelled() => return,
                    event = events.recv() => event,
                };
                let Some(room) = weak.upgrade() else { return };
                match event {
                    Ok(ChatEvent::Connected) => {
                        room.status.connected.store(true, Ordering::Release);
                        *lock(&room.status.last_failure) = None;
                        on_status();
                    }
                    Ok(ChatEvent::CaughtUp { .. }) => {
                        room.status.connected.store(true, Ordering::Release);
                        room.status.caught_up.store(true, Ordering::Release);
                        on_applied();
                        on_status();
                    }
                    Ok(ChatEvent::Disconnected) => {
                        room.status.connected.store(false, Ordering::Release);
                        on_status();
                    }
                    Ok(ChatEvent::Applied) => on_applied(),
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => on_applied(),
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                }
            }
        });
    }

    /// Liveness hint (view attached / foreground): probe or redial now.
    pub(crate) fn kick(&self) {
        if let Some(client) = &lock(&self.slot).client {
            if client.stats().connected {
                client.probe();
            } else {
                client.redial();
            }
        }
    }

    /// Whether this room wants live relays. A chat nobody is looking at,
    /// with nothing to send, detaches: the socket stays (membership, acks,
    /// presence) but the room relays no commits to it, so a busy chat in
    /// the background costs nothing per commit. Attaching catches up from
    /// the cursor ([`ChatClient::set_attached`]).
    pub(crate) fn set_attached(&self, attached: bool) {
        let mut slot = lock(&self.slot);
        slot.detached = !attached;
        if let Some(client) = &slot.client {
            client.set_attached(attached);
        }
    }

    #[cfg(test)]
    pub(crate) fn attached(&self) -> bool {
        !lock(&self.slot).detached
    }

    /// Fresh socket (retry delivery).
    pub(crate) fn redial(&self) {
        if let Some(client) = &lock(&self.slot).client {
            client.redial();
        }
    }

    /// The room has answered this device: its rows and any checkpoint are in, or are
    /// deferred on purpose. An HTTPS pull counts, for a network with no sockets.
    pub(crate) fn answered(&self) -> bool {
        self.status.caught_up.load(Ordering::Acquire)
            || lock(&self.slot).client.as_ref().is_some_and(ChatClient::caught_up)
    }

    pub(crate) fn connected(&self) -> bool {
        lock(&self.slot)
            .client
            .as_ref()
            .is_some_and(|c| c.stats().connected)
    }

    /// Has unacknowledged own writes (never evict / keep the room).
    pub(crate) fn has_pending_pushes(&self) -> bool {
        let slot = lock(&self.slot);
        !slot.unsent.is_empty()
            || match &slot.client {
                Some(client) => client.stats().pending_pushes > 0,
                None => slot.durable_pending,
            }
    }

    pub(crate) fn retry_at_ms(&self) -> Option<i64> {
        let at = self.status.retry_at_ms.load(Ordering::Acquire);
        (at > 0).then_some(at)
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Some(client) = lock(&self.slot).client.take() {
            crate::runtime::shared().spawn(client.shutdown());
        }
        self.persister.settle();
    }
}

#[cfg(test)]
mod persist_tests {
    use super::*;
    use loro::LoroDoc;
    use zeron_doc::{MessagePart, MessageRole, MessageStatus, SessionMessageEntry};

    const CHAT: &str = "chat-room-persist";

    fn open(dir: &std::path::Path) -> Arc<DocsStore> {
        Arc::new(DocsStore::open(dir).unwrap())
    }

    fn entry(id: &str, text: String) -> SessionMessageEntry {
        SessionMessageEntry {
            id: id.into(),
            role: MessageRole::Assistant,
            parts: vec![MessagePart::Text {
                id: format!("{id}-t"),
                text,
            }],
            created_at: 1,
            device_id: "host".into(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            duration_ms: None,
        }
    }

    /// Host writes `count` messages of `bytes_each` text (one commit each).
    /// Pseudo-random letters: real prose, not a repeating pattern the
    /// snapshot encoder would squeeze away.
    fn fill(host: &SessionDoc, from: usize, count: usize, bytes_each: usize) {
        for i in from..from + count {
            let mut x = (i as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
            let text: String = (0..bytes_each)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    (b'a' + (x % 26) as u8) as char
                })
                .collect();
            host.push_message(&entry(&format!("m{i}"), text)).unwrap();
        }
    }

    /// What the room sink does: import the host's delta into the viewer and
    /// tell the persister which cursor that content stands at.
    fn relay(host: &SessionDoc, viewer: &SessionDoc, persister: &Persister, cursor: u64) {
        let delta = host
            .doc()
            .export(ExportMode::updates(&viewer.doc().oplog_vv()))
            .unwrap();
        viewer.doc().import(&delta).unwrap();
        persister.applied(cursor, false);
    }

    fn same(a: &LoroDoc, b: &LoroDoc) -> bool {
        a.oplog_vv() == b.oplog_vv() && a.get_deep_value() == b.get_deep_value()
    }

    fn snapshot_row(store: &DocsStore) -> (Vec<u8>, u64, u32) {
        store.load_snapshot_with_cursor(CHAT).unwrap().unwrap()
    }

    fn log_len(store: &DocsStore) -> usize {
        store.load_snapshot_updates(CHAT).unwrap().len()
    }

    /// Bytes SQLite wrote for the work since the last `reclaim_free_space`
    /// (which checkpoints and truncates the WAL to zero).
    fn wal_bytes(dir: &std::path::Path) -> u64 {
        std::fs::metadata(dir.join("docs.sqlite3-wal")).map_or(0, |m| m.len())
    }

    /// Viewer doc + persister over a fresh store, hydrated from `host` at
    /// `cursor` and compacted once (the first write establishes the base).
    fn hydrated(
        store: &Arc<DocsStore>,
        host: &SessionDoc,
        cursor: u64,
    ) -> (Arc<SessionDoc>, Arc<Persister>) {
        let viewer = Arc::new(SessionDoc::from_doc(LoroDoc::new()));
        let persister = Persister::new(&viewer, store.clone(), CHAT, Persisted::default());
        relay(host, &viewer, &persister, cursor);
        persister.flush();
        assert_eq!(
            persister.compactions(),
            1,
            "first write is the base snapshot"
        );
        assert_eq!(log_len(store), 0);
        (viewer, persister)
    }

    #[test]
    fn room_streams_persist_as_appended_deltas_and_round_trip_on_load() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let host = SessionDoc::init(CHAT).unwrap();
        fill(&host, 0, 50, 200);
        let (viewer, persister) = hydrated(&store, &host, 1);
        let base = snapshot_row(&store);
        assert_eq!(base.1, 1);

        for i in 0..20u64 {
            fill(&host, 50 + i as usize, 1, 200);
            relay(&host, &viewer, &persister, 2 + i);
            persister.flush();
        }
        assert_eq!(log_len(&store), 20, "one appended row per flush");
        assert_eq!(
            persister.compactions(),
            1,
            "streaming never rewrites the snapshot"
        );
        assert_eq!(
            snapshot_row(&store),
            base,
            "snapshot row untouched by appends"
        );
        assert!(store.snapshot_cursor_verified(CHAT).unwrap());

        let loaded = load_local(&store, CHAT);
        assert!(loaded.had_content);
        assert!(
            same(loaded.doc.doc(), host.doc()),
            "snapshot + log == live doc"
        );
        assert_eq!(loaded.persisted.cursor, 21, "newest logged cursor wins");
        assert!(loaded.persisted.has_base);
        assert_eq!(loaded.persisted.log_rows, 20);
        assert_eq!(loaded.persisted.vv, host.doc().oplog_vv());

        // A persister resumed from that state keeps appending from the
        // saved version: no re-export of history, no compaction.
        let viewer2 = Arc::new(loaded.doc);
        let resumed = Persister::new(&viewer2, store.clone(), CHAT, loaded.persisted);
        fill(&host, 70, 1, 200);
        relay(&host, &viewer2, &resumed, 22);
        resumed.flush();
        assert_eq!(log_len(&store), 21);
        assert_eq!(resumed.compactions(), 0);
        let updates = store.load_snapshot_updates(CHAT).unwrap();
        assert!(
            updates.last().unwrap().bytes.len() < 2048,
            "last row is one message's delta"
        );
        assert!(same(load_local(&store, CHAT).doc.doc(), host.doc()));
    }

    #[test]
    fn room_flush_writes_nothing_when_neither_doc_nor_cursor_moved() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let host = SessionDoc::init(CHAT).unwrap();
        fill(&host, 0, 10, 200);
        let (viewer, persister) = hydrated(&store, &host, 5);
        let base = snapshot_row(&store);

        // Spurious wakes: dirty with nothing new, a duplicate import of
        // bytes already held, a settle with a trivial log.
        store.reclaim_free_space();
        for _ in 0..5 {
            persister.dirty(false);
            persister.flush();
        }
        relay(&host, &viewer, &persister, 5); // duplicate: same content, same cursor
        persister.flush();
        persister.settle();
        assert_eq!(wal_bytes(dir.path()), 0, "no SQLite write at all");
        assert_eq!(log_len(&store), 0);
        assert_eq!(snapshot_row(&store), base);

        // A cursor-only advance (own-push ACK) is one tiny row, not a doc write.
        persister.applied(6, true);
        persister.flush();
        let updates = store.load_snapshot_updates(CHAT).unwrap();
        assert_eq!(updates.len(), 1);
        assert!(updates[0].bytes.is_empty());
        assert_eq!(updates[0].cursor, 6);
        assert_eq!(load_local(&store, CHAT).persisted.cursor, 6);
        assert_eq!(snapshot_row(&store), base);
    }

    #[test]
    fn room_compacts_only_past_the_log_threshold() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let host = SessionDoc::init(CHAT).unwrap();
        fill(&host, 0, 5, 50);
        let (viewer, persister) = hydrated(&store, &host, 1);

        for i in 0..COMPACT_LOG_ROWS {
            fill(&host, 5 + i as usize, 1, 8);
            relay(&host, &viewer, &persister, 2 + i);
            persister.flush();
        }
        assert_eq!(log_len(&store) as u64, COMPACT_LOG_ROWS);
        assert_eq!(persister.compactions(), 1);

        // One more row crosses the threshold: snapshot in, log out, atomically.
        fill(&host, 5 + COMPACT_LOG_ROWS as usize, 1, 8);
        relay(&host, &viewer, &persister, 2 + COMPACT_LOG_ROWS);
        persister.flush();
        assert_eq!(persister.compactions(), 2);
        assert_eq!(log_len(&store), 0);
        let (bytes, cursor, epoch) = snapshot_row(&store);
        assert_eq!((cursor, epoch), (2 + COMPACT_LOG_ROWS, CHAT2_DOC_EPOCH));
        let fresh = LoroDoc::new();
        fresh.import(&bytes).unwrap();
        assert!(same(&fresh, host.doc()));
        assert!(same(load_local(&store, CHAT).doc.doc(), host.doc()));

        // The byte threshold works the same way.
        let before = persister.compactions();
        let mut appended = 0u64;
        let mut i = 0;
        while appended <= COMPACT_LOG_BYTES && persister.compactions() == before {
            fill(&host, 10_000 + i, 1, 16 * 1024);
            relay(&host, &viewer, &persister, 5_000 + i as u64);
            persister.flush();
            appended += 16 * 1024;
            i += 1;
        }
        assert_eq!(
            persister.compactions(),
            before + 1,
            "byte threshold compacts"
        );
        assert_eq!(log_len(&store), 0);
        assert!(same(load_local(&store, CHAT).doc.doc(), host.doc()));
    }

    #[test]
    fn room_settle_folds_only_a_log_past_the_idle_bar() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let host = SessionDoc::init(CHAT).unwrap();
        fill(&host, 0, 5, 50);
        let (viewer, persister) = hydrated(&store, &host, 1);

        // A handful of rows: backgrounding flushes the delta, no rewrite.
        for i in 0..5u64 {
            fill(&host, 5 + i as usize, 1, 8);
            relay(&host, &viewer, &persister, 2 + i);
            persister.flush();
        }
        fill(&host, 100, 1, 8);
        relay(&host, &viewer, &persister, 100);
        persister.settle();
        assert_eq!(persister.compactions(), 1);
        assert_eq!(log_len(&store), 6, "settle appended the pending delta");
        assert_eq!(load_local(&store, CHAT).persisted.cursor, 100);

        // Past the idle bar, close/background folds it while nothing is on screen.
        for i in 0..IDLE_COMPACT_LOG_ROWS {
            fill(&host, 200 + i as usize, 1, 8);
            relay(&host, &viewer, &persister, 200 + i);
            persister.flush();
        }
        assert_eq!(persister.compactions(), 1, "the hot path left it alone");
        persister.settle();
        assert_eq!(persister.compactions(), 2);
        assert_eq!(log_len(&store), 0);
        assert!(same(load_local(&store, CHAT).doc.doc(), host.doc()));
        // Settling again with nothing new is a no-op.
        store.reclaim_free_space();
        persister.settle();
        assert_eq!(wal_bytes(dir.path()), 0);
    }

    #[test]
    fn room_recovers_from_a_kill_between_appends() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let host = SessionDoc::init(CHAT).unwrap();
        fill(&host, 0, 10, 100);
        let (viewer, persister) = hydrated(&store, &host, 1);
        for i in 0..10u64 {
            fill(&host, 10 + i as usize, 1, 100);
            relay(&host, &viewer, &persister, 2 + i);
            persister.flush();
        }
        let durable = host.export_snapshot().unwrap();

        // Rows land inside the debounce window, then the process dies: no
        // flush, no settle (the Drop path never runs).
        fill(&host, 20, 3, 100);
        relay(&host, &viewer, &persister, 14);
        drop(persister);
        drop(viewer);
        drop(store);

        let store = open(dir.path());
        let loaded = load_local(&store, CHAT);
        let expect = LoroDoc::new();
        expect.import(&durable).unwrap();
        assert!(
            same(loaded.doc.doc(), &expect),
            "everything up to the last append"
        );
        assert_eq!(
            loaded.persisted.cursor, 11,
            "cursor never runs ahead of content"
        );
        assert!(loaded.persisted.has_base);
        assert_eq!(loaded.persisted.log_rows, 10);

        // Rejoining replays from cursor 11: the lost window comes back and
        // persistence continues incrementally from the saved version.
        let viewer = Arc::new(loaded.doc);
        let persister = Persister::new(&viewer, store.clone(), CHAT, loaded.persisted);
        relay(&host, &viewer, &persister, 14);
        persister.flush();
        assert_eq!(persister.compactions(), 0);
        assert_eq!(log_len(&store), 11);
        assert!(same(load_local(&store, CHAT).doc.doc(), host.doc()));
        assert_eq!(load_local(&store, CHAT).persisted.cursor, 14);
    }

    #[test]
    fn room_loads_pre_log_snapshot_rows_unchanged_and_migrates_on_first_write() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let host = SessionDoc::init(CHAT).unwrap();
        fill(&host, 0, 20, 100);
        let snapshot = host.export_snapshot().unwrap();

        // What the previous persister wrote: a verified whole snapshot, no log.
        store
            .save_verified_snapshot_with_cursor(CHAT, &snapshot, 7, CHAT2_DOC_EPOCH)
            .unwrap();
        let loaded = load_local(&store, CHAT);
        assert!(loaded.had_content);
        assert!(same(loaded.doc.doc(), host.doc()));
        assert_eq!(loaded.persisted.cursor, 7);
        assert!(loaded.persisted.has_base);
        assert_eq!(
            (loaded.persisted.log_rows, loaded.persisted.log_bytes),
            (0, 0)
        );
        // First write after upgrade appends on top of the old row.
        let viewer = Arc::new(loaded.doc);
        let persister = Persister::new(&viewer, store.clone(), CHAT, loaded.persisted);
        fill(&host, 20, 1, 100);
        relay(&host, &viewer, &persister, 8);
        persister.flush();
        assert_eq!(persister.compactions(), 0);
        assert_eq!(log_len(&store), 1);
        assert_eq!(snapshot_row(&store), (snapshot.clone(), 7, CHAT2_DOC_EPOCH));
        assert!(same(load_local(&store, CHAT).doc.doc(), host.doc()));
        assert_eq!(load_local(&store, CHAT).persisted.cursor, 8);

        // An unverified legacy row: content loads, cursor is not trusted, and
        // the first write is a fresh verified snapshot (then increments).
        store
            .save_snapshot_with_cursor(CHAT, &snapshot, 7, CHAT2_DOC_EPOCH)
            .unwrap();
        let loaded = load_local(&store, CHAT);
        assert!(loaded.had_content);
        assert_eq!(loaded.persisted.cursor, 0);
        assert!(!loaded.persisted.has_base);
        let viewer = Arc::new(loaded.doc);
        let persister = Persister::new(&viewer, store.clone(), CHAT, loaded.persisted);
        relay(&host, &viewer, &persister, 9);
        persister.flush();
        assert_eq!(persister.compactions(), 1);
        assert!(store.snapshot_cursor_verified(CHAT).unwrap());
        assert_eq!(snapshot_row(&store).1, 9);
        fill(&host, 21, 1, 100);
        relay(&host, &viewer, &persister, 10);
        persister.flush();
        assert_eq!(persister.compactions(), 1);
        assert_eq!(log_len(&store), 1);
        assert!(same(load_local(&store, CHAT).doc.doc(), host.doc()));

        // A pre-chat2 lineage (epoch 0) is still never imported.
        store
            .save_snapshot_with_cursor(CHAT, &snapshot, 0, 0)
            .unwrap();
        let loaded = load_local(&store, CHAT);
        assert!(!loaded.had_content);
        assert!(!loaded.persisted.has_base);
    }

    /// Micro-benchmark: on a multi-MB doc, bytes SQLite writes per streaming
    /// flush track the delta, not the document. The old persister wrote the
    /// whole snapshot every second; that number is measured here too.
    #[test]
    fn room_streaming_bytes_written_scale_with_the_delta_not_the_doc() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path());
        let host = SessionDoc::init(CHAT).unwrap();
        fill(&host, 0, 3000, 1024);
        let (viewer, persister) = hydrated(&store, &host, 1);
        let snapshot_bytes = snapshot_row(&store).0.len() as u64;
        assert!(
            snapshot_bytes >= 2 * 1024 * 1024,
            "multi-MB doc: {snapshot_bytes}"
        );

        // Before: one whole-snapshot write per streaming second, the doc one
        // small message bigger each time. (An identical blob would be
        // overwritten in place by SQLite and prove nothing.)
        fill(&host, 5_000, 1, 300);
        relay(&host, &viewer, &persister, 2);
        let grown = viewer.export_snapshot().unwrap();
        store.reclaim_free_space();
        store
            .save_verified_snapshot_with_cursor(CHAT, &grown, 2, CHAT2_DOC_EPOCH)
            .unwrap();
        let before_per_second = wal_bytes(dir.path());
        assert!(
            before_per_second >= snapshot_bytes,
            "{before_per_second} < {snapshot_bytes}"
        );

        let measure = |delta_text: usize, ticks: u64, base_index: usize| -> Vec<u64> {
            (0..ticks)
                .map(|i| {
                    fill(&host, base_index + i as usize, 1, delta_text);
                    relay(&host, &viewer, &persister, 1000 + base_index as u64 + i);
                    store.reclaim_free_space();
                    let started = std::time::Instant::now();
                    persister.flush();
                    let cpu = started.elapsed();
                    let bytes = wal_bytes(dir.path());
                    assert!(bytes > 0, "every tick had new content to write");
                    eprintln!(
                        "delta={delta_text}B wal={bytes}B flush={}us",
                        cpu.as_micros()
                    );
                    bytes
                })
                .collect()
        };
        let small = measure(300, 20, 10_000);
        let large = measure(3_000, 20, 20_000);
        assert_eq!(
            persister.compactions(),
            1,
            "no snapshot rewrite while streaming"
        );

        let avg = |v: &[u64]| v.iter().sum::<u64>() / v.len() as u64;
        eprintln!(
            "snapshot={snapshot_bytes}B before={before_per_second}B/s after: 300B delta → {}B/s, 3KB delta → {}B/s",
            avg(&small),
            avg(&large)
        );
        // Each append is a few SQLite pages (row + index), never the doc.
        let page_overhead = 48 * 1024;
        for &bytes in &small {
            assert!(
                bytes <= page_overhead + 4 * 300,
                "small delta wrote {bytes}B"
            );
        }
        for &bytes in &large {
            assert!(
                bytes <= page_overhead + 4 * 3_000,
                "3 KB delta wrote {bytes}B"
            );
        }
        // 20 streaming seconds now cost less than a quarter of ONE old flush.
        assert!(small.iter().sum::<u64>() * 4 < before_per_second);
        assert!(
            avg(&small) * 50 <= before_per_second,
            "≥ 50× fewer bytes per second"
        );
        assert!(same(load_local(&store, CHAT).doc.doc(), host.doc()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sink(store: Arc<DocsStore>, doc: &Arc<SessionDoc>, chat: &str) -> ViewerSink {
        ViewerSink {
            doc: Arc::downgrade(doc),
            store: store.clone(),
            chat_id: chat.into(),
            persister: Persister::new(doc, store, chat, Persisted::default()),
            on_applied: Arc::new(|| {}),
            relay: true,
            defer_checkpoint: Arc::new(AtomicBool::new(false)),
        }
    }

    fn update(text: &str) -> (loro::LoroDoc, Vec<u8>) {
        let doc = loro::LoroDoc::new();
        doc.get_text("t").insert(0, text).unwrap();
        doc.commit();
        let bytes = doc.export(loro::ExportMode::all_updates()).unwrap();
        (doc, bytes)
    }

    #[test]
    fn a_repeat_delivery_writes_nothing_and_a_save_retires_only_what_it_holds() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let doc = Arc::new(SessionDoc::from_doc(loro::LoroDoc::new()));
        let sink = sink(store.clone(), &doc, "chat");
        let (_, first) = update("first");
        assert_eq!(sink.relay_import(&first, false), RelayImport::Applied);
        assert_eq!(sink.relay_import(&first, false), RelayImport::Applied, "idempotent");
        assert_eq!(store.pending_chat_inbox("chat").unwrap().0.len(), 1, "one row, however often it comes");
        assert!(sink.relay_durable());

        sink.persister.flush();
        assert!(store.pending_chat_inbox("chat").unwrap().0.is_empty(), "the save holds it");

        // Saved already, and a later frame arrives: its row outlives the old save.
        let (_, second) = update("second");
        assert_eq!(sink.relay_import(&second, false), RelayImport::Applied);
        assert_eq!(store.pending_chat_inbox("chat").unwrap().0.len(), 1);
        let local = load_local(&store, "chat");
        assert!(local.had_content);
        assert!(local.journaled > 0, "the load knows what it replayed");
        let text = local.doc.doc().get_text("t").to_string();
        assert!(text.contains("first") && text.contains("second"), "{text}");
    }

    #[test]
    fn a_frame_that_parks_keeps_what_it_could_apply_and_says_it_parked() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let doc = Arc::new(SessionDoc::from_doc(loro::LoroDoc::new()));
        let sink = sink(store.clone(), &doc, "chat");
        let (remote, first) = update("first");
        let at = remote.oplog_vv();
        remote.get_text("t").insert(0, "second ").unwrap();
        remote.commit();
        let later = remote.export(loro::ExportMode::updates(&at)).unwrap();
        // Its history hasn't come: it says so, and it's kept apart from what a save
        // retires, since a save doesn't hold it.
        assert_eq!(sink.relay_import(&later, false), RelayImport::Parked);
        assert!(store.pending_chat_inbox("chat").unwrap().0.is_empty());
        assert_eq!(store.pending_chat_inbox(&parked_inbox("chat")).unwrap().0, vec![later.clone()]);
        // A restart now still has it, waiting.
        let reloaded = load_local(&store, "chat");
        assert_eq!(reloaded.doc.doc().get_text("t").to_string(), "");
        assert_eq!(store.pending_chat_inbox(&parked_inbox("chat")).unwrap().0.len(), 1, "still waiting");
        // It lands with its history.
        assert_eq!(sink.relay_import(&first, false), RelayImport::Applied);
        assert_eq!(store.pending_chat_inbox("chat").unwrap().0.len(), 1);
        assert_eq!(doc.doc().get_text("t").to_string(), "second first");
        // Once a load finds it complete, the parked copy goes.
        let complete = load_local(&store, "chat");
        assert_eq!(complete.doc.doc().get_text("t").to_string(), "second first");
        assert!(store.pending_chat_inbox(&parked_inbox("chat")).unwrap().0.is_empty());
    }

    #[test]
    fn a_relayed_update_for_a_doc_thats_gone_isnt_taken_as_read() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let doc = Arc::new(SessionDoc::from_doc(loro::LoroDoc::new()));
        let sink = sink(store, &doc, "chat");
        drop(doc);
        let (_, bytes) = update("x");
        assert_eq!(sink.relay_import(&bytes, false), RelayImport::Unreadable);
    }

    #[test]
    fn an_ack_never_exports_the_doc_on_the_callers_thread() {
        // The client calls this under its lock. An export commits a pending
        // transaction, and its local-update hook queues a push, which takes that lock.
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let doc = Arc::new(SessionDoc::from_doc(loro::LoroDoc::new()));
        let sink = sink(store.clone(), &doc, "chat");
        store.enqueue_chat_update("chat", "sent", &[1]).unwrap();
        let caller = std::thread::current().id();
        let hooked_here = Arc::new(AtomicBool::new(false));
        let flag = hooked_here.clone();
        let _hook = doc.doc().subscribe_local_update(Box::new(move |_| {
            if std::thread::current().id() == caller {
                flag.store(true, Ordering::SeqCst);
            }
            true
        }));
        doc.doc().get_text("t").insert(0, "typed, not committed").unwrap();
        sink.persister.dirty(false);
        sink.acknowledge_update("sent").unwrap();
        assert!(!hooked_here.load(Ordering::SeqCst), "exported under the caller's lock");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !store.pending_chat_updates("chat").unwrap().is_empty() {
            assert!(std::time::Instant::now() < deadline, "the outbox row was never retired");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn a_save_between_journal_rows_never_retires_a_row_it_does_not_hold() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let doc = Arc::new(SessionDoc::from_doc(loro::LoroDoc::new()));
        let sink = sink(store.clone(), &doc, "chat");
        let (_, first) = update("first");
        sink.relay_import(&first, false);
        // A row journaled after the save sampled what it covers survives it: this is
        // that order, spelled out. It's noted only after the flush below.
        let (_, second) = update("second");
        let row = store.journal_chat_inbox("chat", &second).unwrap();
        sink.persister.flush();
        let kept = store.pending_chat_inbox("chat").unwrap();
        assert_eq!(kept.0.len(), 1, "the later row stays");
        assert_eq!(kept.1, row);
        // And the next load reads it back.
        let text = load_local(&store, "chat").doc.doc().get_text("t").to_string();
        assert!(text.contains("first") && text.contains("second"), "{text}");
    }

    #[test]
    fn a_doc_with_nothing_in_it_never_defers_its_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let doc = Arc::new(SessionDoc::from_doc(loro::LoroDoc::new()));
        let sink = sink(store, &doc, "chat");
        sink.defer_checkpoint.store(true, Ordering::Release);
        assert!(!sink.relay_defer_checkpoint(), "with nothing to show, it reads");
        let (_, first) = update("first");
        sink.relay_import(&first, false);
        assert!(sink.relay_defer_checkpoint());
        sink.defer_checkpoint.store(false, Ordering::Release);
        assert!(!sink.relay_defer_checkpoint());
    }

    #[test]
    fn a_route_turns_every_relay_behaviour_on_or_off_together() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let _guard = runtime.enter();
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let doc = Arc::new(SessionDoc::from_doc(loro::LoroDoc::new()));
        let sink = Arc::new(sink(store, &doc, "chat"));
        let handle = RelayHandle::spawn("ios", sink.clone(), RelayPolicy::default());
        let relay = RoomRelay {
            handle: handle.clone(),
            host: Arc::new(Mutex::new(String::new())),
            relayed: Arc::new(AtomicBool::new(false)),
            defer_checkpoint: sink.defer_checkpoint.clone(),
            deferred_since: Mutex::new(None),
            applied: Mutex::new(None),
        };
        let route = RelayRoute {
            generation: 3,
            host: "mac".into(),
            host_reads_queue: true,
            on_screen: true,
            host_online: true,
        };
        relay.apply_route(&route);
        assert!(relay.relayed.load(Ordering::Acquire));
        assert_eq!(*lock(&relay.host), "mac");
        assert!(relay.defer_checkpoint.load(Ordering::Acquire), "the host can answer");

        // On screen with the host gone, only the room can help.
        relay.apply_route(&RelayRoute { host_online: false, ..route.clone() });
        assert!(!relay.defer_checkpoint.load(Ordering::Acquire));

        // Off screen, nobody's waiting for it.
        relay.apply_route(&RelayRoute { host_online: false, on_screen: false, ..route.clone() });
        assert!(relay.defer_checkpoint.load(Ordering::Acquire));

        // Stored: nothing relay-shaped is left.
        relay.apply_route(&RelayRoute { generation: 2, ..route });
        assert!(!relay.relayed.load(Ordering::Acquire));
        assert!(!relay.defer_checkpoint.load(Ordering::Acquire));
    }
}
