//! Stale-only catch-up for chats nobody is looking at.
//!
//! Rooms open only for viewed chats ([`crate::session::ROOM_LINGER_MS`]), so
//! the rest of the workspace is kept current from the one socket that is
//! always up: each host publishes its rooms' head seq on the chat row
//! (`headSeq`, [`zeron_doc::RegistryDoc::set_chat_head`]). A pass compares
//! those heads with where the local copies stand — the persister's cursor
//! for an open session, the store's snapshot + log cursor otherwise — and
//! fetches only the missing tail of the chats that fell behind, over one
//! short-lived HTTPS pull each (`GET /chat2/{id}/rows?after=`), at
//! background priority, a few at a time. Fresh chats cost nothing; archived
//! chats and chats whose host doesn't publish a head are never touched;
//! chats too far behind ([`MAX_TAIL_ROWS`]) are left to the room they get
//! when opened (checkpoint + rows), since their tail is no longer small.
//!
//! Fetched rows land where the room would have put them: imported into the
//! session doc when one is open, else appended raw to the store's update
//! log (what `load_local` replays on top of the snapshot), with the cursor
//! each row carries.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use zeron_sync::chat_frames::{self, RowHeader, RowsDoneHeader, StateHeader, frame_type};

use super::room::{CHAT2_DOC_EPOCH, COMPACT_LOG_BYTES, COMPACT_LOG_ROWS, ChatHttp};
use crate::client::ClientInner;
use crate::{lock, now_ms};

/// A chat whose head is further than this past the local copy is left to
/// its room: the tail is no longer a small delta.
pub(crate) const MAX_TAIL_ROWS: u64 = 500;
/// Stale chats fetched per pass (the rest wait for the next one).
pub(crate) const PASS_CHATS: usize = 8;
/// Tail fetches in flight at once.
const CONCURRENCY: usize = 2;
/// Registry changes coalesce for this long before a pass.
pub(crate) const DEBOUNCE: Duration = Duration::from_secs(3);
/// Passes a registry change schedules are at least this far apart (a
/// streaming host moves a head every few seconds); a foreground return and
/// a registry (re)join bypass it.
pub(crate) const MIN_INTERVAL: Duration = Duration::from_secs(15);
/// Per-chat retry after a failed or inconclusive fetch (doubles, capped).
const RETRY_BASE: Duration = Duration::from_secs(30);
const RETRY_CAP: Duration = Duration::from_secs(600);

/// Counters (tests, diagnostics).
#[derive(Default)]
pub(crate) struct Stats {
    pub passes: AtomicU64,
    /// Tail fetches issued.
    pub pulls: AtomicU64,
    /// Rows applied (into a doc or the log).
    pub rows: AtomicU64,
    /// Row payload bytes applied.
    pub bytes: AtomicU64,
    /// Chats skipped as too far behind.
    pub too_far: AtomicU64,
}

pub(crate) struct CatchUp {
    wake: Arc<Notify>,
    urgent: AtomicBool,
    last_pass_ms: AtomicI64,
    /// Per-chat `(failures, retry_at_ms)`.
    retry: Mutex<HashMap<String, (u32, i64)>>,
    debounce_ms: AtomicU64,
    min_interval_ms: AtomicU64,
    pub(crate) stats: Stats,
}

impl CatchUp {
    pub(crate) fn new() -> Self {
        Self {
            wake: Arc::new(Notify::new()),
            urgent: AtomicBool::new(false),
            last_pass_ms: AtomicI64::new(0),
            retry: Mutex::new(HashMap::new()),
            debounce_ms: AtomicU64::new(DEBOUNCE.as_millis() as u64),
            min_interval_ms: AtomicU64::new(MIN_INTERVAL.as_millis() as u64),
            stats: Stats::default(),
        }
    }

    /// Tests: tighter pacing.
    #[cfg(test)]
    pub(crate) fn set_pacing(&self, debounce: Duration, min_interval: Duration) {
        self.debounce_ms
            .store(debounce.as_millis() as u64, Ordering::Release);
        self.min_interval_ms
            .store(min_interval.as_millis() as u64, Ordering::Release);
    }

    /// A registry change landed: run a pass after the debounce, no sooner
    /// than [`MIN_INTERVAL`] after the last.
    pub(crate) fn schedule(&self) {
        self.wake.notify_one();
    }

    /// Foreground return / registry (re)join: a pass as soon as the
    /// debounce lets through, regardless of spacing.
    pub(crate) fn schedule_now(&self) {
        self.urgent.store(true, Ordering::Release);
        self.wake.notify_one();
    }

    pub(crate) fn start(&self, inner: &Arc<ClientInner>, cancel: CancellationToken) {
        let weak = Arc::downgrade(inner);
        let wake = self.wake.clone();
        crate::runtime::shared().spawn(async move {
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = wake.notified() => {}
                }
                let debounce = match weak.upgrade().and_then(|inner| {
                    inner
                        .live()
                        .map(|live| live.catchup.debounce_ms.load(Ordering::Acquire))
                }) {
                    Some(ms) => Duration::from_millis(ms),
                    None => return,
                };
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(debounce) => {}
                }
                // Spacing: a pass scheduled too soon after the last one
                // waits it out (an urgent one arriving meanwhile cuts in).
                let wait = {
                    let Some(inner) = weak.upgrade() else { return };
                    let Some(live) = inner.live() else { return };
                    let this = &live.catchup;
                    let since = now_ms() - this.last_pass_ms.load(Ordering::Acquire);
                    let spacing = this.min_interval_ms.load(Ordering::Acquire) as i64;
                    (!this.urgent.load(Ordering::Acquire) && since < spacing)
                        .then(|| Duration::from_millis((spacing - since) as u64))
                };
                if let Some(wait) = wait {
                    let deadline = tokio::time::Instant::now() + wait;
                    loop {
                        tokio::select! {
                            _ = cancel.cancelled() => return,
                            _ = tokio::time::sleep_until(deadline) => break,
                            _ = wake.notified() => {
                                let urgent = weak.upgrade().and_then(|inner| {
                                    inner.live().map(|live| live.catchup.urgent.load(Ordering::Acquire))
                                });
                                match urgent {
                                    Some(true) => break,
                                    Some(false) => {}
                                    None => return,
                                }
                            }
                        }
                    }
                }
                let Some(inner) = weak.upgrade() else { return };
                let Some(live) = inner.live() else { return };
                let this = &live.catchup;
                this.urgent.store(false, Ordering::Release);
                if !inner.is_foreground() {
                    // Nothing syncs in the background; the foreground return
                    // schedules an urgent pass.
                    continue;
                }
                this.last_pass_ms.store(now_ms(), Ordering::Release);
                let more = run_pass(&weak, &cancel).await;
                if more {
                    // Stale chats past this pass's share: another pass once
                    // the spacing allows.
                    wake.notify_one();
                }
            }
        });
    }

    fn retry_due(&self, chat_id: &str, now: i64) -> bool {
        lock(&self.retry)
            .get(chat_id)
            .is_none_or(|(_, at)| *at <= now)
    }

    fn note_failure(&self, chat_id: &str) {
        let mut retry = lock(&self.retry);
        let entry = retry.entry(chat_id.to_owned()).or_insert((0, 0));
        entry.0 += 1;
        let wait = RETRY_BASE
            .saturating_mul(1u32 << (entry.0 - 1).min(8))
            .min(RETRY_CAP);
        entry.1 = now_ms() + wait.as_millis() as i64;
    }

    fn note_success(&self, chat_id: &str) {
        lock(&self.retry).remove(chat_id);
    }
}

/// Where a chat's local copy stands.
#[derive(Clone, Copy)]
struct Local {
    cursor: u64,
    /// Rows go into the open session's doc (else the store's log).
    in_doc: bool,
}

/// One pass. `true` when stale chats were left for another pass.
async fn run_pass(weak: &Weak<ClientInner>, cancel: &CancellationToken) -> bool {
    let Some(inner) = weak.upgrade() else {
        return false;
    };
    let Some(live) = inner.live() else {
        return false;
    };
    let catchup = &live.catchup;
    catchup.stats.passes.fetch_add(1, Ordering::AcqRel);
    let heads = inner.workspace.mutate(|doc| doc.chat_heads());
    if heads.is_empty() {
        return false;
    }
    let store = live.store.clone();
    let cursors =
        match tokio::task::spawn_blocking(move || store.chat_cursors(CHAT2_DOC_EPOCH)).await {
            Ok(Ok(cursors)) => cursors,
            Ok(Err(err)) => {
                tracing::warn!(error = %err, "catch-up: cursor read failed");
                return false;
            }
            Err(_) => return false,
        };
    let on_disk: HashMap<String, zeron_sync::ChatCursor> = cursors
        .into_iter()
        .map(|cursor| (cursor.doc_id.clone(), cursor))
        .collect();
    let now = now_ms();
    let mut stale: Vec<(zeron_doc::ChatHead, Local)> = Vec::new();
    for head in heads {
        if !catchup.retry_due(&head.chat_id, now) {
            continue;
        }
        let local = match inner.session_core(&head.chat_id) {
            Some(core) => {
                if core.room().is_some() {
                    continue; // the room is syncing it
                }
                let Some(persister) = core.persister() else {
                    continue;
                };
                if !persister.has_base() {
                    continue; // never verified against the room: open does it
                }
                Local {
                    cursor: persister.cursor(),
                    in_doc: true,
                }
            }
            None => {
                let Some(cursor) = on_disk.get(&head.chat_id) else {
                    continue; // never opened here: nothing to append to
                };
                if cursor.log_rows >= COMPACT_LOG_ROWS || cursor.log_bytes >= COMPACT_LOG_BYTES {
                    continue; // the log wants a compaction first (open does it)
                }
                Local {
                    cursor: cursor.cursor,
                    in_doc: false,
                }
            }
        };
        if head.head_seq <= local.cursor {
            continue; // fresh
        }
        if head.head_seq - local.cursor > MAX_TAIL_ROWS {
            catchup.stats.too_far.fetch_add(1, Ordering::AcqRel);
            tracing::debug!(chat = %head.chat_id, behind = head.head_seq - local.cursor, "catch-up: too far behind; left to its room");
            continue;
        }
        stale.push((head, local));
    }
    if stale.is_empty() {
        return false;
    }
    // Smallest tails first: the most of the workspace current for the least.
    stale.sort_by_key(|(head, local)| head.head_seq - local.cursor);
    let more = stale.len() > PASS_CHATS;
    stale.truncate(PASS_CHATS);
    tracing::debug!(chats = stale.len(), more, "catch-up: fetching stale tails");
    let gate = Arc::new(tokio::sync::Semaphore::new(CONCURRENCY));
    let mut tasks = tokio::task::JoinSet::new();
    for (head, local) in stale {
        let weak = weak.clone();
        let gate = gate.clone();
        let cancel = cancel.clone();
        tasks.spawn(async move {
            let Ok(_permit) = gate.acquire().await else {
                return;
            };
            tokio::select! {
                _ = cancel.cancelled() => {}
                _ = fetch_tail(weak, head, local) => {}
            }
        });
    }
    drop(inner);
    while tasks.join_next().await.is_some() {}
    more
}

/// Decoded `GET /rows` body: the state header, the rows (seq, payload) and
/// whether `rowsDone` arrived (else the body was truncated).
struct Tail {
    state: StateHeader,
    rows: Vec<(u64, Vec<u8>)>,
    done: Option<RowsDoneHeader>,
}

fn parse_tail(body: &[u8]) -> Option<Tail> {
    let mut frames = Vec::new();
    let mut off = 0usize;
    while off + 4 <= body.len() {
        let len = u32::from_le_bytes(body[off..off + 4].try_into().ok()?) as usize;
        off += 4;
        if off + len > body.len() {
            break;
        }
        if let Some(frame) = chat_frames::decode(&body[off..off + len]) {
            frames.push(frame);
        }
        off += len;
    }
    let mut frames = frames.into_iter();
    let first = frames.next()?;
    if first.kind != frame_type::STATE {
        return None;
    }
    let state: StateHeader = serde_json::from_value(first.header).ok()?;
    let mut rows = Vec::new();
    let mut done = None;
    for frame in frames {
        match frame.kind {
            frame_type::ROW => {
                if let Ok(row) = serde_json::from_value::<RowHeader>(frame.header) {
                    rows.push((row.seq, frame.payload));
                }
            }
            frame_type::ROWS_DONE => {
                done = serde_json::from_value::<RowsDoneHeader>(frame.header).ok();
            }
            _ => {}
        }
    }
    Some(Tail { state, rows, done })
}

async fn fetch_tail(weak: Weak<ClientInner>, head: zeron_doc::ChatHead, local: Local) {
    let Some(inner) = weak.upgrade() else { return };
    let Some(live) = inner.live() else { return };
    let http = ChatHttp {
        bearer: super::LiveBackend::bearer(&inner),
        edge: live.edge.clone(),
        chat_id: head.chat_id.clone(),
        device_id: inner.config.device_id.clone(),
        host: Arc::new(Mutex::new(head.device_id.clone())),
        relay: inner.config.relay_layer,
    };
    live.catchup.stats.pulls.fetch_add(1, Ordering::AcqRel);
    drop(inner);
    let fetched = tokio::time::timeout(
        Duration::from_secs(60),
        http.fetch_rows_with(local.cursor, zeron_sync::budget::Priority::Background),
    )
    .await;
    let Some(inner) = weak.upgrade() else { return };
    let Some(live) = inner.live() else { return };
    let body = match fetched {
        Ok(Ok(body)) => body,
        Ok(Err(err)) => {
            tracing::debug!(chat = %head.chat_id, error = %err, "catch-up: tail fetch failed");
            live.catchup.note_failure(&head.chat_id);
            return;
        }
        Err(_) => {
            live.catchup.note_failure(&head.chat_id);
            return;
        }
    };
    let Some(tail) = parse_tail(&body) else {
        live.catchup.note_failure(&head.chat_id);
        return;
    };
    // The tail must continue the local copy exactly: rows trimmed into a
    // checkpoint (seqFloor past the cursor) or a hole mean the room's
    // checkpoint path is needed — on open.
    if tail.state.seq_floor > local.cursor
        || tail
            .rows
            .first()
            .is_some_and(|(seq, _)| *seq != local.cursor + 1)
        || tail.rows.windows(2).any(|pair| pair[1].0 != pair[0].0 + 1)
    {
        tracing::debug!(chat = %head.chat_id, "catch-up: tail not contiguous with the local copy; left to its room");
        live.catchup.note_failure(&head.chat_id);
        return;
    }
    if tail.rows.is_empty() {
        // The head marker ran ahead of the room (or the row was trimmed):
        // nothing to apply; try again later rather than every pass.
        live.catchup.note_failure(&head.chat_id);
        return;
    }
    let rows = tail.rows.len() as u64;
    let bytes: u64 = tail.rows.iter().map(|(_, b)| b.len() as u64).sum();
    let applied = match inner.session_core(&head.chat_id) {
        Some(core) if core.room().is_none() => {
            // The session is open without a room: straight into its doc,
            // the persister logs the delta.
            let Some(persister) = core.persister() else {
                return;
            };
            for (seq, payload) in &tail.rows {
                if let Err(err) = core.doc().doc().import(payload) {
                    tracing::warn!(chat = %head.chat_id, seq, error = %err, "catch-up: row import failed; skipping");
                }
                persister.applied(*seq, false);
            }
            core.schedule_refresh();
            true
        }
        Some(_) => false, // a room opened meanwhile: it owns the sync now
        None if local.in_doc => false, // the session was evicted meanwhile
        None => {
            let store = live.store.clone();
            let chat_id = head.chat_id.clone();
            let updates: Vec<(Vec<u8>, u64)> = tail
                .rows
                .into_iter()
                .map(|(seq, bytes)| (bytes, seq))
                .collect();
            match tokio::task::spawn_blocking(move || {
                store.append_snapshot_updates(&chat_id, &updates)
            })
            .await
            {
                Ok(Ok(())) => true,
                Ok(Err(err)) => {
                    tracing::warn!(chat = %head.chat_id, error = %err, "catch-up: log append failed");
                    false
                }
                Err(_) => false,
            }
        }
    };
    if applied {
        live.catchup.stats.rows.fetch_add(rows, Ordering::AcqRel);
        live.catchup.stats.bytes.fetch_add(bytes, Ordering::AcqRel);
        live.catchup.note_success(&head.chat_id);
        tracing::debug!(chat = %head.chat_id, rows, bytes, done = tail.done.is_some(), "catch-up: tail applied");
        if tail.done.is_none() {
            // Truncated body: the rest next pass.
            live.catchup.schedule();
        }
    }
}
