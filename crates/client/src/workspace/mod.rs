//! The workspace registry replica and its derived [`WorkspaceSnapshot`].
//!
//! The replica is a [`RegistryDoc`] shared (`Arc<Mutex<_>>`) with the
//! `zeron_sync::RegistryClient` in live mode; Demo mode's replica is
//! local-only (writes fold straight into its rows). Reads materialize
//! the rows once per registry *generation* (cached), so the 1 Hz time-driven
//! re-derivation (staleness, presence expiry, send grace) never re-decodes.

mod view;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use zeron_doc::{
    KIND_CHATS, KIND_SESSIONS, RegistryChanges, RegistryDoc, RegistryRow, StoredRow, WorkspaceState,
};
use zeron_proto::agents::AgentRow;
use zeron_proto::{CheckoutChangeRequestStatus, SidebarPreferences};
use zeron_sync::DocsStore;

pub(crate) use view::{DeriveContext, device_online};
pub use view::{
    DeviceView, FrontPage, PROJECT_COLOR_COUNT, ProjectRef, ProjectView, PullRequestGroups,
    SearchField, SearchHit, SectionView, SessionRow, WorkspaceSnapshot, project_color_index,
    relative_time_label,
};

use crate::{lock, read, write};

#[derive(Clone)]
struct StateCache {
    generation: u64,
    state: Arc<WorkspaceState>,
    prefs: Option<SidebarPreferences>,
    agents: Arc<Vec<AgentRow>>,
}

/// What the next derive has to rebuild. Registry events name their rows;
/// anything time- or presence-driven rebuilds every row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DeriveScope {
    Full,
    /// Only these chats' inputs (chat or session rows) changed.
    Rows(HashSet<String>),
}

impl DeriveScope {
    fn widen(&mut self, changes: &RegistryChanges) {
        if changes.all || changes.touches_other_kinds() {
            *self = Self::Full;
            return;
        }
        if changes
            .ids(zeron_doc::KIND_DEVICES)
            .chain(changes.ids(zeron_doc::KIND_SPACES))
            .next()
            .is_some()
        {
            *self = Self::Full;
            return;
        }
        if let Self::Rows(ids) = self {
            ids.extend(
                changes
                    .ids(KIND_CHATS)
                    .chain(changes.ids(KIND_SESSIONS))
                    .map(str::to_owned),
            );
        }
    }
}

/// Stored rows as registry rows; a row that fails to decode is logged and
/// skipped (the server copy re-syncs it).
pub(crate) fn decode_rows(rows: &[StoredRow]) -> Vec<RegistryRow> {
    rows.iter()
        .filter_map(|stored| match zeron_doc::decode_row(stored) {
            Ok(row) => Some(row),
            Err(err) => {
                tracing::warn!(kind = %stored.kind, id = %stored.id, error = %err, "registry: stored row unreadable");
                None
            }
        })
        .collect()
}

pub(crate) struct WorkspaceStore {
    doc: Arc<Mutex<RegistryDoc>>,
    /// Where cold (archived) chats' rows live until something asks for them;
    /// `None` for a replica with nothing cold (Demo).
    cold_store: Option<Arc<DocsStore>>,
    presence: Mutex<HashMap<String, i64>>,
    change_requests: Mutex<Vec<CheckoutChangeRequestStatus>>,
    cache: Mutex<Option<StateCache>>,
    /// Rows changed since the last derive (widened to `Full` by anything
    /// that is not a chat/session row change).
    pending_scope: Mutex<DeriveScope>,
    snapshot: RwLock<Arc<WorkspaceSnapshot>>,
    recompute: Mutex<()>,
    revision: AtomicU64,
    session_list: crate::session_list::SeenDisplay,
    transcript_density: crate::transcript_density::SeenDensity,
}

impl WorkspaceStore {
    pub(crate) fn new(doc: RegistryDoc, cold_store: Option<Arc<DocsStore>>) -> Self {
        Self {
            doc: Arc::new(Mutex::new(doc)),
            cold_store,
            presence: Mutex::new(HashMap::new()),
            change_requests: Mutex::new(Vec::new()),
            cache: Mutex::new(None),
            pending_scope: Mutex::new(DeriveScope::Full),
            snapshot: RwLock::new(Arc::new(WorkspaceSnapshot::default())),
            recompute: Mutex::new(()),
            revision: AtomicU64::new(0),
            session_list: Default::default(),
            transcript_density: Default::default(),
        }
    }

    /// The shared replica (handed to `RegistryClient` in live mode).
    #[allow(dead_code)] // live registry client
    pub(crate) fn doc(&self) -> &Arc<Mutex<RegistryDoc>> {
        &self.doc
    }

    pub(crate) fn mutate<R>(&self, f: impl FnOnce(&mut RegistryDoc) -> R) -> R {
        f(&mut lock(&self.doc))
    }

    /// Materialized rows + sidebar prefs, re-read only when the replica's
    /// generation moved.
    pub(crate) fn state(&self) -> (Arc<WorkspaceState>, Option<SidebarPreferences>) {
        let cached = self.cached();
        (cached.state, cached.prefs)
    }

    /// Every Agent row (archived included), cached like [`Self::state`].
    pub(crate) fn agents(&self) -> Arc<Vec<AgentRow>> {
        self.cached().agents
    }

    fn cached(&self) -> StateCache {
        self.cached_with_scope(false).0
    }

    /// [`Self::cached`], and with `take_scope` the rows changed since the
    /// last derive, handed over under the same lock so a concurrent reader
    /// cannot drain changes into a scope this derive then discards.
    fn cached_with_scope(&self, take_scope: bool) -> (StateCache, Option<DeriveScope>) {
        let mut doc = lock(&self.doc);
        let generation = doc.generation();
        let mut cache = lock(&self.cache);
        let take = |scope: &Mutex<DeriveScope>| {
            take_scope.then(|| std::mem::replace(&mut *lock(scope), DeriveScope::Rows(HashSet::new())))
        };
        if let Some(cached) = cache.as_ref()
            && cached.generation == generation
        {
            return (cached.clone(), take(&self.pending_scope));
        }
        // Re-read only the rows this generation touched; the first read
        // (and any whole-doc replace) materializes everything.
        let changes = doc.drain_changes();
        lock(&self.pending_scope).widen(&changes);
        let fresh = match cache.take() {
            Some(mut cached) if !changes.all => {
                let state = Arc::make_mut(&mut cached.state);
                if let Err(err) = doc.refresh_state(state, &changes) {
                    tracing::warn!(error = %err, "registry read failed");
                }
                if changes.touches_other_kinds() {
                    cached.prefs = doc.sidebar_preferences();
                    cached.agents = Arc::new(doc.agents());
                }
                cached.generation = generation;
                cached
            }
            _ => StateCache {
                generation,
                state: Arc::new(doc.read_all().unwrap_or_else(|err| {
                    tracing::warn!(error = %err, "registry read failed");
                    WorkspaceState {
                        devices: vec![],
                        spaces: vec![],
                        chats: vec![],
                        sessions: vec![],
                        bots: vec![],
                    }
                })),
                prefs: doc.sidebar_preferences(),
                agents: Arc::new(doc.agents()),
            },
        };
        *cache = Some(fresh.clone());
        (fresh, take(&self.pending_scope))
    }

    /// The chat row, warming it first when it is cold (an archived chat
    /// opened by id — a deep link, a widget, a notification).
    pub(crate) fn chat(&self, chat_id: &str) -> Option<zeron_proto::Chat> {
        let find = || {
            self.state()
                .0
                .chats
                .iter()
                .find(|c| c.id == chat_id)
                .cloned()
        };
        find().or_else(|| self.warm_chats(&[chat_id.to_owned()]).then(find).flatten())
    }

    /// A Grok Bot row (`cursor-bot:<slot>:<sessionId>`).
    pub(crate) fn bot(&self, id: &str) -> Option<zeron_proto::Bot> {
        self.state().0.bots.iter().find(|b| b.id == id).cloned()
    }

    /// Whether any chat is cold (its rows on disk only).
    pub(crate) fn has_cold(&self) -> bool {
        lock(&self.doc).cold_ids().next().is_some()
    }

    /// Load the cold chats among `chat_ids` into the replica. `true` when
    /// anything was warmed (the replica's generation moved).
    pub(crate) fn warm_chats(&self, chat_ids: &[String]) -> bool {
        let Some(store) = &self.cold_store else {
            return false;
        };
        let ids: Vec<String> = {
            let doc = lock(&self.doc);
            chat_ids
                .iter()
                .filter(|id| doc.is_cold(id))
                .cloned()
                .collect()
        };
        if ids.is_empty() {
            return false;
        }
        match store.load_registry_chat_rows(&ids) {
            Ok(rows) => {
                let warmed = self.warm(&rows);
                // A cold mark with no rows behind it (a store edited by
                // hand) must not make every lookup hit the disk again.
                let missing: Vec<String> = ids
                    .into_iter()
                    .filter(|id| !rows.iter().any(|r| &r.id == id))
                    .collect();
                if !missing.is_empty() {
                    lock(&self.doc).forget_cold(&missing);
                }
                warmed
            }
            Err(err) => {
                tracing::warn!(error = %err, "registry: cold chat rows not loaded");
                false
            }
        }
    }

    /// Load every cold chat (the archive view, a search). `true` when
    /// anything was warmed.
    pub(crate) fn warm_archived(&self) -> bool {
        let Some(store) = &self.cold_store else {
            return false;
        };
        if !self.has_cold() {
            return false;
        }
        match store.load_registry_cold_rows() {
            Ok(rows) => self.warm(&rows),
            Err(err) => {
                tracing::warn!(error = %err, "registry: cold rows not loaded");
                false
            }
        }
    }

    fn warm(&self, rows: &[StoredRow]) -> bool {
        let rows = decode_rows(rows);
        let mut doc = lock(&self.doc);
        let before = doc.generation();
        doc.warm_rows(rows);
        doc.generation() != before
    }

    pub(crate) fn set_presence(&self, device_id: &str, at_ms: i64) {
        lock(&self.presence).insert(device_id.to_owned(), at_ms);
    }

    #[allow(dead_code)] // live registry client
    pub(crate) fn replace_presence(&self, presence: HashMap<String, i64>) {
        *lock(&self.presence) = presence;
    }

    pub(crate) fn presence(&self) -> HashMap<String, i64> {
        lock(&self.presence).clone()
    }

    /// Latest-wins upsert of one checkout's PR resolution.
    pub(crate) fn put_change_request(&self, status: CheckoutChangeRequestStatus) {
        let mut all = lock(&self.change_requests);
        all.retain(|s| {
            !(s.device_id == status.device_id
                && s.cwd == status.cwd
                && s.branch == status.branch
                && s.checkout_id == status.checkout_id)
        });
        all.push(status);
    }

    pub(crate) fn snapshot(&self) -> Arc<WorkspaceSnapshot> {
        read(&self.snapshot).clone()
    }

    /// Re-derive; returns the new revision when content changed.
    pub(crate) fn recompute(
        &self,
        self_device_id: &str,
        send_states: &HashMap<String, crate::SendState>,
        synced: bool,
    ) -> Option<u64> {
        let _serial = lock(&self.recompute);
        let (
            StateCache {
                state,
                prefs,
                agents,
                ..
            },
            scope,
        ) = self.cached_with_scope(true);
        let scope = scope.unwrap_or(DeriveScope::Full);
        let presence = self.presence();
        let change_requests = lock(&self.change_requests).clone();
        let forge_prs = crate::forge_prs::summaries(&self.doc);
        let previous = self.snapshot();
        // Rows outside the scope keep their previous `Arc` when their clock-,
        // presence- and send-driven inputs agree (`view::row_inputs_unchanged`).
        let changed = match (&scope, previous.revision) {
            (DeriveScope::Rows(ids), revision) if revision > 0 => Some(ids),
            _ => None,
        };
        let mut next = view::derive(
            &state,
            prefs.as_ref(),
            &agents,
            &DeriveContext {
                self_device_id,
                now: chrono::Utc::now(),
                presence: &presence,
                change_requests: &change_requests,
                forge_prs: &forge_prs,
                send_states,
                synced,
                previous: Some(&previous),
                changed,
            },
        );
        let display_moved = self.session_list.moved(&self.doc);
        let density_moved = self.transcript_density.moved(&self.doc);
        if previous.revision > 0
            && next.content_hash() == previous.content_hash()
            && !display_moved
            && !density_moved
        {
            return None;
        }
        let revision = self.revision.fetch_add(1, Ordering::AcqRel) + 1;
        next.revision = revision;
        next.stamp_changes(&previous, revision);
        *write(&self.snapshot) = Arc::new(next);
        Some(revision)
    }
}

/// Registry fixtures shared by the client's registry tests.
#[cfg(test)]
pub(crate) mod test_support {
    use std::collections::BTreeMap;

    use zeron_doc::{RegistryDoc, RegistryRow};
    use zeron_proto::{Chat, Session, SessionStatus};

    pub(crate) fn ts(ms: i64) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::from_timestamp_millis(ms).unwrap()
    }

    pub(crate) fn chat(id: &str, title: &str) -> Chat {
        Chat {
            id: id.into(),
            device_id: "mac".into(),
            title: Some(title.into()),
            archived: false,
            cwd: None,
            branch: None,
            checkout_id: None,
            source_context: None,
            config: None,
            next_config: None,
            last_message_preview: None,
            last_message_author: None,
            last_message_at: Some(ts(1_000)),
            created_at: ts(1_000),
            harness_session_id: None,
            harness_session_cwd: None,
            harness_session_harness: None,
            parent_chat_id: None,
            space_id: None,
            last_seen_at: None,
            room_gen: None,
            child_kind: None,
            sleep: None,
            ..Default::default()
        }
    }

    pub(crate) fn session(chat_id: &str, updated_ms: i64) -> Session {
        Session {
            chat_id: chat_id.into(),
            device_id: "mac".into(),
            status: SessionStatus::Idle,
            last_completed_turn: None,
            last_turn_outcome: None,
            terminal_activity: None,
            running_subagents: 0,
            started_at: None,
            updated_at: ts(updated_ms),
            background_tasks: Vec::new(),
            waiting: None,
            blocked_on_wait: false,
        }
    }

    /// Play the doc's queued writes through a stand-in server: every op
    /// becomes (part of) an authoritative row, echoed back and acked, so the
    /// doc ends with no pending batches and real per-field clocks. Only
    /// upserts of fresh rows are expected (fixtures, not conflicts).
    pub(crate) fn settle(doc: &mut RegistryDoc) {
        let mut rows: BTreeMap<(String, String), RegistryRow> = BTreeMap::new();
        let batches = doc.take_pushable();
        for batch in &batches {
            for op in &batch.ops {
                let row = rows
                    .entry((op.kind.clone(), op.id.clone()))
                    .or_insert_with(|| RegistryRow {
                        kind: op.kind.clone(),
                        id: op.id.clone(),
                        seq: 1,
                        deleted: false,
                        del_hlc: None,
                        fields: BTreeMap::new(),
                        clocks: BTreeMap::new(),
                    });
                for (field, value) in op.set.iter().flatten() {
                    row.fields.insert(field.clone(), value.clone());
                    row.clocks.insert(field.clone(), op.hlc.clone());
                }
            }
        }
        let seq = doc.cursor() + 1;
        let _ = doc.apply_rows(seq, rows.into_values().collect());
        for batch in &batches {
            doc.ack_batch(&batch.batch, seq);
        }
        assert_eq!(doc.pending_len(), 0);
    }

    /// `total` chats with a session each, the first `archived` archived,
    /// all authoritative.
    pub(crate) fn settled_registry(device: &str, total: usize, archived: usize) -> RegistryDoc {
        let mut doc = RegistryDoc::new(device);
        for i in 0..total {
            let id = format!("chat-{i:04}");
            let mut c = chat(&id, &format!("Chat {i}"));
            c.archived = i < archived;
            c.last_message_at = Some(ts(1_000_000 + i as i64 * 1_000));
            doc.upsert_chat(&c).unwrap();
            doc.upsert_session(&session(&id, 1_000_000 + i as i64 * 1_000))
                .unwrap();
            if i % 50 == 49 {
                settle(&mut doc);
            }
        }
        settle(&mut doc);
        doc
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{settled_registry, ts};
    use super::*;
    use zeron_proto::{Chat, Session, SessionStatus};

    /// Archived chats are not in the snapshot until something asks for them:
    /// one by id (`chat`), or all of them (`warm_archived`).
    #[test]
    fn registry_cold_chats_stay_out_of_the_snapshot_until_warmed() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(DocsStore::open(dir.path()).unwrap());
        let mut source = settled_registry("phone", 30, 10);
        source.demote_archived();
        source.mark_persist_all();
        let write = store
            .save_registry_batch(&source.take_persist_batch().unwrap())
            .unwrap();
        assert_eq!(write.rows, 60);

        let load = store.load_registry().unwrap().unwrap();
        assert_eq!(load.cold_ids.len(), 10);
        assert_eq!(load.warm.len(), 40);
        let doc = RegistryDoc::from_stored(&load.meta, &load.warm, load.cold_ids, "phone").unwrap();
        let ws = WorkspaceStore::new(doc, Some(store.clone()));
        assert!(ws.has_cold());
        let ids = |ws: &WorkspaceStore| {
            let mut ids: Vec<String> = ws.state().0.chats.iter().map(|c| c.id.clone()).collect();
            ids.sort();
            ids
        };
        assert_eq!(ids(&ws).len(), 20);
        assert!(!ids(&ws).iter().any(|id| id.as_str() < "chat-0010"));
        ws.recompute("phone", &HashMap::new(), true);
        assert_eq!(ws.snapshot().sessions.len(), 20);

        // A cold chat looked up by id is warmed on the spot …
        let warmed = ws.chat("chat-0003").unwrap();
        assert!(warmed.archived);
        assert_eq!(ids(&ws).len(), 21);
        assert!(ws.mutate(|doc| !doc.is_cold("chat-0003") && doc.is_cold("chat-0004")));
        // … an unknown id is not …
        assert!(ws.chat("chat-9999").is_none());
        assert_eq!(ids(&ws).len(), 21);
        // … and the archive view warms the rest, after which the snapshot
        // matches a workspace that never went cold.
        assert!(ws.warm_archived());
        assert!(!ws.has_cold());
        assert_eq!(ids(&ws).len(), 30);
        assert!(!ws.warm_archived(), "nothing left to warm");
        ws.recompute("phone", &HashMap::new(), true);
        assert_eq!(ws.snapshot().sessions.len(), 30);
        let full = settled_registry("phone", 30, 10).read_all().unwrap();
        let mut mine = ws.state().0.as_ref().clone();
        mine.chats.sort_by(|a, b| a.id.cmp(&b.id));
        mine.sessions.sort_by(|a, b| a.chat_id.cmp(&b.chat_id));
        let mut theirs = full;
        theirs.chats.sort_by(|a, b| a.id.cmp(&b.id));
        theirs.sessions.sort_by(|a, b| a.chat_id.cmp(&b.chat_id));
        assert_eq!(mine.chats, theirs.chats);
        assert_eq!(mine.sessions.len(), theirs.sessions.len());
        // Warming wrote nothing: the rows were already on disk.
        let batch = ws.mutate(|doc| doc.take_persist_batch().unwrap());
        assert!(batch.rows.is_empty());
    }

    fn chat(id: &str, title: &str) -> Chat {
        Chat {
            id: id.into(),
            device_id: "mac".into(),
            title: Some(title.into()),
            archived: false,
            cwd: None,
            branch: None,
            checkout_id: None,
            source_context: None,
            config: None,
            next_config: None,
            last_message_preview: None,
            last_message_author: None,
            last_message_at: Some(ts(1_000)),
            created_at: ts(1_000),
            harness_session_id: None,
            harness_session_cwd: None,
            harness_session_harness: None,
            parent_chat_id: None,
            space_id: None,
            last_seen_at: None,
            room_gen: None,
            child_kind: None,
            sleep: None,
            ..Default::default()
        }
    }

    /// A host that applies `rows_changed_since(its revision)` after every
    /// recompute (dropping rows the snapshot no longer has) holds exactly
    /// the rows of a full lift.
    #[test]
    fn applying_row_deltas_equals_a_full_lift() {
        let store = WorkspaceStore::new(RegistryDoc::new("phone"), None);
        let mut rng = 7u64;
        let mut next = move || {
            rng = rng
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            rng >> 33
        };
        let mut held: HashMap<String, Arc<SessionRow>> = HashMap::new();
        let mut seen = 0u64;
        for step in 0..120u64 {
            let id = format!("c{}", next() % 7);
            store.mutate(|doc| match next() % 5 {
                0 | 1 => doc.upsert_chat(&chat(&id, &format!("t{step}"))).unwrap(),
                2 => {
                    doc.delete_chat(&id).unwrap();
                }
                3 => doc
                    .upsert_session(&Session {
                        chat_id: id.clone(),
                        device_id: "mac".into(),
                        status: if next() % 2 == 0 {
                            SessionStatus::Working
                        } else {
                            SessionStatus::Idle
                        },
                        last_completed_turn: None,
                        last_turn_outcome: None,
                        terminal_activity: None,
                        running_subagents: 0,
                        started_at: None,
                        updated_at: chrono::Utc::now(),
                        background_tasks: Vec::new(),
                        waiting: None,
                        blocked_on_wait: false,
                    })
                    .unwrap(),
                _ => {
                    doc.rename_chat(&id, &format!("r{step}")).unwrap();
                }
            });
            // Sometimes the host misses a revision (two recomputes per lift).
            let lifts = 1 + next() % 2;
            for _ in 0..lifts {
                store.recompute("phone", &HashMap::new(), true);
            }
            let snapshot = store.snapshot();
            for row in snapshot.rows_changed_since(seen) {
                held.insert(row.id.clone(), row.clone());
            }
            held.retain(|id, _| snapshot.sessions.contains_key(id));
            seen = snapshot.revision;
            let full: HashMap<String, SessionRow> = snapshot
                .sessions
                .iter()
                .map(|(id, row)| (id.clone(), (**row).clone()))
                .collect();
            let mine: HashMap<String, SessionRow> = held
                .iter()
                .map(|(id, row)| (id.clone(), (**row).clone()))
                .collect();
            assert_eq!(mine, full, "step {step}");
        }
    }
}
