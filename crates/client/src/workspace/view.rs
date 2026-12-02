//! Workspace view models — plain data, rebuilt from the registry replica and
//! cheap to diff (every row carries a content-hash `revision`, and unchanged
//! rows keep their `Arc` across snapshots).
//!
//! Ordering mirrors the desktop sidebar (`Shell::sidebar_visible_order`,
//! "In one list" + "Last updated"): pinned sessions in their shared manual
//! order, then the user's sections (each in its placed order), then everything
//! else by recency ([`zeron_proto::view::sort_active`] keys). Archived and
//! child (side/subagent) chats never appear in the active lists, nor do Agent
//! coordinators (listed as [`WorkspaceSnapshot::agents`]), and a chat
//! pointing at a deleted project is hidden (projectless chats are first-class).

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use zeron_doc::WorkspaceState;
use zeron_proto::agents::AgentRow;
use zeron_proto::view::{attention_rank, display_status, project_key, representative_space};
use zeron_proto::{
    Bot, ChangeRequestState, ChangeRequestSummary, Chat, ChatIndicator, CheckoutChangeRequestStatus,
    Device, Session, SidebarPreferences, SleepState, Space, WaitingKind,
};

use crate::agents::{AgentContext, AgentView, agent_views, coordinator_chat_ids};
use crate::catalog;
use crate::connectivity::{PRESENCE_FRESH_MS, SendState};

/// Size of the project color palette [`ProjectRef::color_index`] indexes —
/// the desktop's monogram palette (`ui/src/shell/project_icon.rs`).
pub const PROJECT_COLOR_COUNT: u32 = 8;

/// Stable palette slot for a project, exactly as the desktop picks its
/// monogram tone: 32-bit FNV-1a of the project's path (`"home"` without a
/// project), so a project has the same color on every device.
pub fn project_color_index(space_path: &str) -> u32 {
    let hash = space_path.bytes().fold(2_166_136_261u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(16_777_619)
    });
    hash % PROJECT_COLOR_COUNT
}

/// Compact age label for list rows: `now`, `34m`, `4h`, `2d` (legacy
/// `relativeTime`). Future timestamps read as `now`.
pub fn relative_time_label(at_ms: i64, now_ms: i64) -> String {
    match relative_time_parts(at_ms, now_ms) {
        (_, "now") => "now".to_owned(),
        (n, unit) => format!("{n}{unit}"),
    }
}

/// `(value, unit)` behind [`relative_time_label`]; the unit is `"now"`,
/// `"m"`, `"h"` or `"d"`.
fn relative_time_parts(at_ms: i64, now_ms: i64) -> (i64, &'static str) {
    let secs = (now_ms - at_ms).max(0) / 1000;
    match secs {
        0..60 => (0, "now"),
        60..3_600 => (secs / 60, "m"),
        3_600..86_400 => (secs / 3_600, "h"),
        _ => (secs / 86_400, "d"),
    }
}

/// Whether `label` is what [`relative_time_label`] would say now — without
/// formatting (this runs per row per derive).
fn relative_time_label_matches(label: &str, at_ms: i64, now_ms: i64) -> bool {
    match relative_time_parts(at_ms, now_ms) {
        (_, "now") => label == "now",
        (n, unit) => {
            label
                .strip_suffix(unit)
                .and_then(|digits| digits.parse::<i64>().ok())
                == Some(n)
        }
    }
}

/// The first instant (epoch ms, `> now_ms`) at which
/// [`relative_time_label`] of `at_ms` changes.
pub(crate) fn relative_time_label_until(at_ms: i64, now_ms: i64) -> i64 {
    let elapsed_ms = (now_ms - at_ms).max(0);
    let step = match elapsed_ms / 1000 {
        // Future stamps read `now` too, until a minute after they land.
        0..60 => return at_ms + 60_000,
        60..3_600 => 60_000,
        3_600..86_400 => 3_600_000,
        _ => 86_400_000,
    };
    at_ms + (elapsed_ms / step + 1) * step
}

/// The first instant at which a live session's staleness gate flips (its
/// `updatedAt` plus the window), or `i64::MAX` when nothing on the row is
/// waiting on the clock.
fn session_stale_until(session: Option<&Session>, now_ms: i64) -> i64 {
    use zeron_proto::SessionStatus::{AwaitingInput, Working};
    let Some(session) = session else {
        return i64::MAX;
    };
    let live = matches!(session.status, Working | AwaitingInput)
        || matches!(session.activity_status(), Working | AwaitingInput);
    if !live {
        return i64::MAX;
    }
    let edge = session.updated_at.timestamp_millis() + zeron_proto::view::SESSION_STALE_MS + 1;
    if edge > now_ms { edge } else { i64::MAX }
}

/// When the clock next changes something on this row (label, staleness).
fn row_until(chat: &Chat, session: Option<&Session>, now_ms: i64) -> i64 {
    relative_time_label_until(sort_key(chat).timestamp_millis(), now_ms)
        .min(session_stale_until(session, now_ms))
}

fn hash_summary(h: &mut impl Hasher, summary: Option<&ChangeRequestSummary>) {
    match summary {
        None => 0u8.hash(h),
        Some(pr) => {
            1u8.hash(h);
            pr.provider.hash(h);
            pr.number.hash(h);
            pr.title.hash(h);
            pr.url.hash(h);
            (pr.state as u8).hash(h);
            pr.base_ref.hash(h);
            pr.head_ref.hash(h);
        }
    }
}

/// Fingerprint of every row input that lives outside the registry and is
/// not time-until-driven: which devices are online right now, send states,
/// change requests and Forge PRs. Equal fingerprints (and a clock before
/// [`WorkspaceSnapshot::rows_valid_until_ms`]) mean a row whose registry
/// rows did not change derives to exactly what it was.
fn inputs_fingerprint(cx: &DeriveContext<'_>) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let now_ms = cx.now.timestamp_millis();
    cx.self_device_id.hash(&mut h);
    let mut fresh: Vec<&str> = cx
        .presence
        .iter()
        .filter(|(_, at)| now_ms - **at < PRESENCE_FRESH_MS)
        .map(|(device, _)| device.as_str())
        .collect();
    fresh.sort_unstable();
    fresh.hash(&mut h);
    let mut sends: Vec<(&str, SendState)> = cx
        .send_states
        .iter()
        .map(|(id, state)| (id.as_str(), *state))
        .collect();
    sends.sort_unstable_by(|a, b| a.0.cmp(b.0));
    sends.hash(&mut h);
    cx.change_requests.len().hash(&mut h);
    for status in cx.change_requests {
        status.checkout_id.hash(&mut h);
        status.device_id.hash(&mut h);
        status.cwd.hash(&mut h);
        status.branch.hash(&mut h);
        hash_summary(&mut h, status.change_request.as_ref());
    }
    let mut prs: Vec<(&String, &ChangeRequestSummary)> = cx.forge_prs.iter().collect();
    prs.sort_unstable_by(|a, b| a.0.cmp(b.0));
    prs.len().hash(&mut h);
    for (id, pr) in prs {
        id.hash(&mut h);
        hash_summary(&mut h, Some(pr));
    }
    h.finish()
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProjectRef {
    pub id: String,
    pub name: String,
    pub color_index: u32,
}

/// One session row, as every list renders it.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionRow {
    pub id: String,
    /// Content hash of every field below — equal ⇒ nothing to redraw.
    pub revision: u64,
    /// Display title ("New session" when untitled).
    pub title: String,
    pub has_title: bool,
    pub preview: Option<String>,
    /// What the chat is doing right now, only while Working: live terminal
    /// work or the latest reply ([`zeron_proto::view::live_activity`]).
    /// Never the user's prompt — `None` until the child has done something.
    pub activity: Option<String>,
    /// `None` = projectless session (runs in the host's home folder).
    pub project: Option<ProjectRef>,
    pub device_id: String,
    pub device_name: Option<String>,
    pub device_online: bool,
    /// Runs on its own Cloud machine (which a send wakes).
    pub is_cloud: bool,
    pub harness: Option<String>,
    pub harness_label: Option<String>,
    pub model: Option<String>,
    pub model_label: Option<String>,
    pub reasoning: Option<String>,
    pub branch: Option<String>,
    pub cwd: Option<String>,
    pub indicator: ChatIndicator,
    /// Native host status (45s staleness-gated). Stop/busy logic keys off
    /// this; terminal reports and outgoing sends are not native run evidence.
    pub host_indicator: ChatIndicator,
    /// Run start of the live turn while Working/AwaitingInput.
    pub working_since_ms: Option<i64>,
    /// `last_message_at`, falling back to `created_at` (the sort key).
    pub last_activity_ms: i64,
    /// [`relative_time_label`] of `last_activity_ms` at derive time (the 1 Hz
    /// re-derive refreshes it; it changes at most once a minute).
    pub time_label: String,
    pub created_at_ms: i64,
    pub unseen: bool,
    pub archived: bool,
    pub pinned: bool,
    pub section_id: Option<String>,
    pub pull_request: Option<ChangeRequestSummary>,
    /// Oldest unadopted send from this device, if any.
    pub send_state: Option<SendState>,
    pub parent_chat_id: Option<String>,
    /// A child its parent's agent delegated to ([`zeron_proto::ChildKind::Subagent`]).
    pub delegated: bool,
    /// What it waits on while [`ChatIndicator::Waiting`], first things first,
    /// each in a line ("Codex · Mac mini · Fix the parser"): empty when it
    /// only blocks on another chat mid-turn.
    pub waiting_on: Vec<String>,
    /// Since when (ms).
    pub waiting_since_ms: Option<i64>,
    /// A subagent it delegated to asks the person for approval or an answer.
    pub child_asks: bool,
    /// Sync room generation (2 = chat2; 1 = legacy, not dialable).
    pub room_gen: u32,
    /// Asleep until then (ms; the Activity view's Asleep), as
    /// [`Chat::sleep_state`] reads it at derive time. `None` when awake or
    /// woken.
    pub sleep_until_ms: Option<i64>,
    /// Woke from sleep then (ms: its time came, or it asked for the person)
    /// and not seen since. `None` otherwise.
    pub woke_at_ms: Option<i64>,
    /// Waiting ([`ChatIndicator::Waiting`]) on a background process its
    /// agent said it waits on: one the person may stop waiting on
    /// (`StopWaiting`). A background agent's wait isn't theirs to end.
    pub waits_on_process: bool,
    /// [`zeron_proto::cursor_cloud::PROVIDER`] on a chat the edge mirrors from
    /// a Cursor Cloud agent; `None` on every ordinary chat.
    pub provider: Option<String>,
    /// Cursor Cloud: the agent's page on cursor.com.
    pub cursor_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SectionView {
    pub id: String,
    pub name: String,
    pub collapsed: bool,
    pub sessions: Vec<Arc<SessionRow>>,
}

/// The "Threads" page — the desktop sidebar.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FrontPage {
    pub pinned: Vec<Arc<SessionRow>>,
    pub sections: Vec<SectionView>,
    pub recent: Vec<Arc<SessionRow>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectView {
    pub id: String,
    pub name: String,
    pub path: String,
    pub color_index: u32,
    pub device_id: String,
    pub device_name: Option<String>,
    pub device_online: bool,
    /// Lives on Cloud alone: a GitHub repository each session clones.
    pub is_cloud: bool,
    /// The GitHub repository (`owner/name`) behind it, when known: Cloud
    /// can run its sessions when it reaches it.
    pub github_repo: Option<String>,
    pub git_detected: bool,
    pub created_at_ms: i64,
    /// [`zeron_proto::cursor_cloud::PROVIDER`] on a project the edge mirrors
    /// from Cursor Cloud (a Cursor project, or an account's inbox).
    pub provider: Option<String>,
    /// Cursor Cloud: the project's page on cursor.com.
    pub cursor_url: Option<String>,
    /// The repository project this checkout belongs to
    /// ([`zeron_proto::view::project_key`]): clones and worktrees of one
    /// repository, on any device, share it.
    pub group_key: String,
    /// The group's name — its representative checkout's — shared by every
    /// member, like `color_index`.
    pub group_name: String,
    /// Most urgent indicator among its active sessions (Idle when none).
    pub indicator: ChatIndicator,
    pub unseen_count: u32,
    /// Active sessions, recency order (the desktop's by-project grouping).
    pub sessions: Vec<Arc<SessionRow>>,
}

/// Sessions with a change request, by provider state. (The proto carries no
/// draft flag yet — drafts read as Open.)
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PullRequestGroups {
    pub open: Vec<Arc<SessionRow>>,
    pub merged: Vec<Arc<SessionRow>>,
    pub closed: Vec<Arc<SessionRow>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceView {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub online: bool,
    pub last_seen_ms: Option<i64>,
    pub version: Option<String>,
    pub capabilities: Vec<String>,
    /// Can run sessions (desktop/server engines — not phones).
    pub is_execution_host: bool,
    /// This device.
    pub is_self: bool,
    pub session_count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchField {
    Title,
    Project,
    Branch,
    Preview,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    pub session: Arc<SessionRow>,
    pub score: u32,
    /// The strongest field that matched.
    pub field: SearchField,
}

/// Everything the workspace screens render. Immutable; replaced wholesale.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WorkspaceSnapshot {
    /// Bumped only when content changed.
    pub revision: u64,
    pub computed_at_ms: i64,
    /// Sidebar preferences are known (cached or synced) — pin/section edits
    /// are allowed. False on a fresh install before the first registry sync.
    pub pins_ready: bool,
    /// The registry has reached this device at least once (or demo).
    pub synced: bool,
    pub front: FrontPage,
    pub projects: Vec<ProjectView>,
    /// Active sessions without a project.
    pub projectless: Vec<Arc<SessionRow>>,
    pub pull_requests: PullRequestGroups,
    pub archived: Vec<Arc<SessionRow>>,
    pub devices: Vec<DeviceView>,
    /// Non-archived Agents, oldest first.
    pub agents: Vec<Arc<AgentView>>,
    /// Grok Bots mirrored from Cursor accounts, newest activity first.
    pub bots: Vec<Bot>,
    /// Cloud's per-session machines: never listed, but a chat hosted on one
    /// still needs its version and capabilities.
    cloud_machines: Vec<DeviceView>,
    /// Every chat row (archived and children included), by id.
    pub sessions: HashMap<String, Arc<SessionRow>>,
    children: HashMap<String, Vec<Arc<SessionRow>>>,
    content_hash: u64,
    /// The revision at which each row last changed (its `Arc` was replaced).
    /// Filled by the store, so a UI that saw revision `n` can lift only the
    /// rows newer than `n` ([`Self::rows_changed_since`]).
    changed_at: HashMap<String, u64>,
    /// [`inputs_fingerprint`] of the derive that built this snapshot.
    inputs_fingerprint: u64,
    /// Until this instant (epoch ms) no row changes with the clock alone
    /// (no time label rolls over, no live session goes stale). A derive
    /// before it, with the same [`Self::inputs_fingerprint`], rebuilds only
    /// the rows whose registry rows changed.
    rows_valid_until_ms: i64,
    /// Rows this derive actually rebuilt (the rest kept their `Arc`).
    pub(crate) built_rows: usize,
}

impl WorkspaceSnapshot {
    pub fn session(&self, chat_id: &str) -> Option<&Arc<SessionRow>> {
        self.sessions.get(chat_id)
    }

    pub fn project(&self, space_id: &str) -> Option<&ProjectView> {
        self.projects.iter().find(|p| p.id == space_id)
    }

    /// The listed Agent whose coordinator is `chat_id`.
    pub fn agent_for_chat(&self, chat_id: &str) -> Option<&Arc<AgentView>> {
        self.agents.iter().find(|a| a.chat_id == chat_id)
    }

    /// Any device by id, a Cloud session machine included.
    pub fn device(&self, device_id: &str) -> Option<&DeviceView> {
        self.devices
            .iter()
            .chain(&self.cloud_machines)
            .find(|d| d.id == device_id)
    }

    /// Execution hosts (new-session / new-project pickers).
    pub fn execution_devices(&self) -> Vec<DeviceView> {
        self.devices
            .iter()
            .filter(|d| d.is_execution_host)
            .cloned()
            .collect()
    }

    /// Side chats / subagent chats hanging off `parent_id`, recency order.
    pub fn children(&self, parent_id: &str) -> &[Arc<SessionRow>] {
        self.children.get(parent_id).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn content_hash(&self) -> u64 {
        self.content_hash
    }

    /// Rows that changed after revision `since` (every row when `since` is
    /// 0 or ahead of this snapshot).
    pub fn rows_changed_since(&self, since: u64) -> impl Iterator<Item = &Arc<SessionRow>> {
        let all = since == 0 || since > self.revision;
        self.sessions.iter().filter_map(move |(id, row)| {
            (all || self.changed_at.get(id).copied().unwrap_or(self.revision) > since)
                .then_some(row)
        })
    }

    /// Stamp `changed_at` for a snapshot about to become `revision`, from
    /// the snapshot it replaces (rows that kept their `Arc` keep their stamp).
    pub(crate) fn stamp_changes(&mut self, previous: &WorkspaceSnapshot, revision: u64) {
        self.changed_at = self
            .sessions
            .iter()
            .map(|(id, row)| {
                let kept = previous
                    .sessions
                    .get(id)
                    .filter(|p| Arc::ptr_eq(p, row))
                    .map(|_| {
                        previous
                            .changed_at
                            .get(id)
                            .copied()
                            .unwrap_or(previous.revision)
                    });
                (id.clone(), kept.unwrap_or(revision))
            })
            .collect();
    }

    /// Case-insensitive search over titles, project names, branches and
    /// previews. Every whitespace-separated term must match some field.
    /// Active sessions rank above archived ones; ties break by recency.
    pub fn search(&self, query: &str, limit: usize) -> Vec<SearchHit> {
        let terms: Vec<String> = query.split_whitespace().map(|t| t.to_lowercase()).collect();
        if terms.is_empty() {
            return Vec::new();
        }
        let mut hits: Vec<SearchHit> = self
            .sessions
            .values()
            .filter(|row| row.parent_chat_id.is_none())
            .filter_map(|row| score_row(row, &terms).map(|(score, field)| (row, score, field)))
            .map(|(row, score, field)| SearchHit {
                session: row.clone(),
                score: if row.archived { score / 2 } else { score },
                field,
            })
            .collect();
        hits.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then(b.session.last_activity_ms.cmp(&a.session.last_activity_ms))
                .then(a.session.id.cmp(&b.session.id))
        });
        hits.truncate(limit);
        hits
    }
}

fn score_row(row: &SessionRow, terms: &[String]) -> Option<(u32, SearchField)> {
    let title = row.title.to_lowercase();
    let project = row
        .project
        .as_ref()
        .map(|p| p.name.to_lowercase())
        .unwrap_or_default();
    let branch = row.branch.as_deref().unwrap_or("").to_lowercase();
    let preview = row.preview.as_deref().unwrap_or("").to_lowercase();
    let mut total = 0u32;
    let mut best: Option<(u32, SearchField)> = None;
    for term in terms {
        let candidates = [
            (&title, SearchField::Title, 100u32),
            (&project, SearchField::Project, 40),
            (&branch, SearchField::Branch, 30),
            (&preview, SearchField::Preview, 20),
        ];
        let mut term_best: Option<(u32, SearchField)> = None;
        for (haystack, field, weight) in candidates {
            if let Some(at) = haystack.find(term.as_str()) {
                let prefix_bonus =
                    if at == 0 || !haystack.as_bytes()[at - 1].is_ascii_alphanumeric() {
                        weight / 2
                    } else {
                        0
                    };
                let score = weight + prefix_bonus;
                if term_best.is_none_or(|(s, _)| score > s) {
                    term_best = Some((score, field));
                }
            }
        }
        let (score, field) = term_best?;
        total += score;
        if best.is_none_or(|(s, _)| score > s) {
            best = Some((score, field));
        }
    }
    best.map(|(_, field)| (total, field))
}

/// Inputs that are not in the registry replica.
pub(crate) struct DeriveContext<'a> {
    pub self_device_id: &'a str,
    pub now: DateTime<Utc>,
    /// Newest presence heartbeat per device (epoch ms).
    pub presence: &'a HashMap<String, i64>,
    pub change_requests: &'a [CheckoutChangeRequestStatus],
    /// Forge-hosted chats' PRs by chat id (`crate::forge_prs`).
    pub forge_prs: &'a HashMap<String, ChangeRequestSummary>,
    /// Oldest-unadopted-send state per chat (open sessions only).
    pub send_states: &'a HashMap<String, SendState>,
    pub synced: bool,
    pub previous: Option<&'a WorkspaceSnapshot>,
    /// Chats whose registry inputs (chat or session row) changed since
    /// `previous`. `None` rebuilds every row. With `Some`, a chat outside the
    /// set keeps its previous row unless one of the inputs that live outside
    /// the registry moved for it (see [`row_inputs_unchanged`]). Callers
    /// must pass `None` when spaces, devices or sidebar preferences changed.
    pub changed: Option<&'a HashSet<String>>,
}

/// Whether `previous` still describes `chat` given the non-registry inputs:
/// the clock (relative time label, staleness-gated indicators), presence,
/// the send state and the change request. The chat and session rows
/// themselves are assumed unchanged; spaces, devices and preferences too.
fn row_inputs_unchanged(
    previous: &SessionRow,
    chat: &Chat,
    rc: &RowContext<'_>,
    cx: &DeriveContext<'_>,
) -> bool {
    let now_ms = cx.now.timestamp_millis();
    let session = rc.sessions.get(chat.id.as_str()).copied();
    relative_time_label_matches(&previous.time_label, previous.last_activity_ms, now_ms)
        && previous.indicator == display_status(chat, session, cx.now)
        && previous.host_indicator == zeron_proto::view::native_display_status(chat, session, cx.now)
        && previous.device_online
            == (is_cloud_device(&chat.device_id)
                || device_online(&chat.device_id, cx.presence, cx.self_device_id, now_ms))
        && previous.send_state == cx.send_states.get(&chat.id).copied()
        && previous.pull_request.as_ref()
            == change_request_for_chat(chat, cx.change_requests)
                .or_else(|| cx.forge_prs.get(&chat.id))
}

/// A device's display name, or `None` when it has none worth showing (blank,
/// or the engine's legacy `unknown-device` sentinel). Never an id.
pub(crate) fn device_display_name(device: &Device) -> Option<String> {
    let name = device.name.trim();
    (!name.is_empty() && name != "unknown-device").then(|| name.to_owned())
}

const CLOUD_NAME: &str = "Cloud";

/// A Cloud device: the logical one Cloud projects belong to, or a session's
/// own machine.
pub(crate) fn is_cloud_device(device_id: &str) -> bool {
    device_id.starts_with(zeron_proto::CLOUD_DEVICE_PREFIX)
}

fn is_execution_host(device: &Device) -> bool {
    !matches!(device.platform.as_str(), "ios" | "android" | "ipados")
}

pub(crate) fn device_online(
    device_id: &str,
    presence: &HashMap<String, i64>,
    self_device_id: &str,
    now_ms: i64,
) -> bool {
    device_id == self_device_id
        // A Cursor account is not a machine that checks in: the edge hosts it.
        || zeron_proto::cursor_cloud::is_cursor_cloud_device(device_id)
        || presence
            .get(device_id)
            .is_some_and(|at| now_ms - at < PRESENCE_FRESH_MS)
}

fn sort_key(chat: &Chat) -> DateTime<Utc> {
    chat.last_message_at.unwrap_or(chat.created_at)
}

fn sort_recency(rows: &mut [&Chat]) {
    rows.sort_by(|a, b| sort_key(b).cmp(&sort_key(a)).then_with(|| a.id.cmp(&b.id)));
}

/// desktop `change_request_for_chat`: the latest resolution for the chat's
/// own (device, repo root, branch, checkout).
pub(crate) fn change_request_for_chat<'a>(
    chat: &Chat,
    statuses: &'a [CheckoutChangeRequestStatus],
) -> Option<&'a ChangeRequestSummary> {
    let source = chat.source_context.as_ref()?;
    let branch = source.branch.trim();
    if branch.is_empty() {
        return None;
    }
    statuses
        .iter()
        .find(|status| {
            status.device_id == chat.device_id
                && status.cwd == source.repo_root
                && status.branch == branch
                && !status.checkout_id.is_empty()
                && status.checkout_id == source.checkout_id
        })
        .and_then(|status| status.change_request.as_ref())
}

fn hash_row(row: &SessionRow) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    row.id.hash(&mut h);
    row.title.hash(&mut h);
    row.has_title.hash(&mut h);
    row.preview.hash(&mut h);
    row.activity.hash(&mut h);
    row.project.hash(&mut h);
    row.device_id.hash(&mut h);
    row.device_name.hash(&mut h);
    row.device_online.hash(&mut h);
    row.is_cloud.hash(&mut h);
    row.harness.hash(&mut h);
    row.model.hash(&mut h);
    row.reasoning.hash(&mut h);
    row.branch.hash(&mut h);
    row.cwd.hash(&mut h);
    attention_rank(row.indicator).hash(&mut h);
    attention_rank(row.host_indicator).hash(&mut h);
    row.working_since_ms.hash(&mut h);
    row.last_activity_ms.hash(&mut h);
    row.time_label.hash(&mut h);
    row.created_at_ms.hash(&mut h);
    row.unseen.hash(&mut h);
    row.archived.hash(&mut h);
    row.pinned.hash(&mut h);
    row.section_id.hash(&mut h);
    if let Some(pr) = &row.pull_request {
        pr.number.hash(&mut h);
        pr.url.hash(&mut h);
        pr.title.hash(&mut h);
        (pr.state as u8).hash(&mut h);
    }
    row.send_state.hash(&mut h);
    row.parent_chat_id.hash(&mut h);
    row.room_gen.hash(&mut h);
    row.sleep_until_ms.hash(&mut h);
    row.woke_at_ms.hash(&mut h);
    row.waits_on_process.hash(&mut h);
    row.provider.hash(&mut h);
    row.cursor_url.hash(&mut h);
    row.delegated.hash(&mut h);
    row.waiting_on.hash(&mut h);
    row.waiting_since_ms.hash(&mut h);
    row.child_asks.hash(&mut h);
    h.finish()
}

struct RowContext<'a> {
    all_spaces: &'a [Space],
    spaces: HashMap<&'a str, &'a Space>,
    devices: HashMap<&'a str, &'a Device>,
    sessions: HashMap<&'a str, &'a Session>,
    pinned: HashSet<&'a str>,
    section_of: HashMap<&'a str, &'a str>,
    /// Chats a delegated child of which asks the person something.
    asking_under: HashSet<&'a str>,
}

/// One thing a chat waits on: a child chat's agent, its device where that's
/// another one, and its task; anything else by its label.
fn waiting_line(on: &zeron_proto::WaitingOn, chat: &Chat, rc: &RowContext<'_>) -> String {
    let mut parts: Vec<String> = Vec::new();
    if on.kind == WaitingKind::SubagentChat {
        parts.extend(on.harness.map(|h| catalog::harness_label(h.as_str())));
        parts.extend(
            on.device_id
                .as_deref()
                .filter(|device| *device != chat.device_id)
                .and_then(|device| rc.devices.get(device))
                .and_then(|device| device_display_name(device)),
        );
    }
    parts.push(zeron_proto::view::single_line(&on.label));
    parts.join(" · ")
}

fn build_row(chat: &Chat, rc: &RowContext<'_>, cx: &DeriveContext<'_>) -> Arc<SessionRow> {
    let now_ms = cx.now.timestamp_millis();
    let session = rc.sessions.get(chat.id.as_str()).copied();
    let send_state = cx.send_states.get(&chat.id).copied();
    let host_indicator = zeron_proto::view::native_display_status(chat, session, cx.now);
    // A delegated child isn't listed: what it asks the person shows on its
    // parent, unless that is at work (it answers what it can).
    let child_asks = rc.asking_under.contains(chat.id.as_str());
    let own = display_status(chat, session, cx.now);
    let indicator = match own {
        ChatIndicator::Waiting | ChatIndicator::Completed | ChatIndicator::Idle if child_asks => {
            ChatIndicator::AwaitingInput
        }
        own => own,
    };
    let (sleep_until_ms, woke_at_ms) = match chat.sleep_state(cx.now) {
        SleepState::Awake => (None, None),
        SleepState::Asleep { until } => (Some(until.timestamp_millis()), None),
        SleepState::Woke { at } => (None, Some(at.timestamp_millis())),
    };
    let waits_on_process = indicator == ChatIndicator::Waiting
        && zeron_proto::view::waiting(session, cx.now)
            .is_some_and(|w| w.on.iter().any(|on| on.kind == WaitingKind::Process));
    // (Still waiting while a child's ask shows over it.)
    let waiting = session.filter(|_| own == ChatIndicator::Waiting);
    let waiting_on = waiting
        .and_then(|s| zeron_proto::view::waiting(Some(s), cx.now))
        .map(|w| w.on.iter().map(|on| waiting_line(on, chat, rc)).collect())
        .unwrap_or_default();
    let waiting_since_ms = waiting
        .and_then(|s| s.waiting.as_ref().map(|w| w.since).or(s.started_at))
        .map(|since| since.timestamp_millis());
    let working_since_ms = match host_indicator {
        ChatIndicator::Working | ChatIndicator::AwaitingInput => session
            .and_then(|s| s.started_at)
            .map(|t| t.timestamp_millis()),
        _ => None,
    };
    let project = chat
        .space_id
        .as_deref()
        .and_then(|id| rc.spaces.get(id))
        .map(|space| ProjectRef {
            id: space.id.clone(),
            name: space.display_name().to_owned(),
            // Clones of one repository share their representative's color.
            color_index: project_color_index(&representative_space(rc.all_spaces, space).path),
        });
    let device = rc.devices.get(chat.device_id.as_str());
    let config = chat.config.as_ref();
    let harness = config.and_then(|c| {
        serde_json::to_value(c.harness)
            .ok()?
            .as_str()
            .map(str::to_owned)
    });
    let model = config.and_then(|c| c.model.clone());
    let reasoning = config
        .and_then(|c| c.reasoning)
        .and_then(|r| serde_json::to_value(r).ok()?.as_str().map(str::to_owned));
    let title = chat
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    let mut row = SessionRow {
        id: chat.id.clone(),
        revision: 0,
        title: title.unwrap_or("New session").to_owned(),
        has_title: title.is_some(),
        preview: chat
            .last_message_preview
            .as_deref()
            .map(zeron_proto::view::single_line)
            .filter(|p| !p.is_empty()),
        activity: (indicator == ChatIndicator::Working)
            .then(|| zeron_proto::view::live_activity(chat, session))
            .flatten(),
        project,
        device_id: chat.device_id.clone(),
        device_name: if is_cloud_device(&chat.device_id) {
            Some(CLOUD_NAME.to_owned())
        } else {
            device.and_then(|d| device_display_name(d))
        },
        device_online: is_cloud_device(&chat.device_id)
            || device_online(&chat.device_id, cx.presence, cx.self_device_id, now_ms),
        is_cloud: is_cloud_device(&chat.device_id),
        harness_label: harness.as_deref().map(catalog::harness_label),
        model_label: match (harness.as_deref(), model.as_deref()) {
            (Some(h), Some(m)) => Some(catalog::model_label(h, m)),
            (None, Some(m)) => Some(m.to_owned()),
            _ => None,
        },
        harness,
        model,
        reasoning,
        branch: chat
            .source_context
            .as_ref()
            .map(|s| s.branch.clone())
            .or_else(|| chat.branch.clone())
            .filter(|b| !b.trim().is_empty()),
        cwd: chat.cwd.clone(),
        indicator,
        host_indicator,
        working_since_ms,
        last_activity_ms: sort_key(chat).timestamp_millis(),
        time_label: relative_time_label(sort_key(chat).timestamp_millis(), now_ms),
        created_at_ms: chat.created_at.timestamp_millis(),
        unseen: zeron_proto::view::has_unseen_activity(chat, session),
        archived: chat.archived,
        pinned: rc.pinned.contains(chat.id.as_str()),
        section_id: rc.section_of.get(chat.id.as_str()).map(|s| (*s).to_owned()),
        pull_request: change_request_for_chat(chat, cx.change_requests)
            .or_else(|| cx.forge_prs.get(&chat.id))
            .cloned(),
        send_state,
        parent_chat_id: chat.parent_chat_id.clone(),
        delegated: chat.child_kind == Some(zeron_proto::ChildKind::Subagent),
        waiting_on,
        waiting_since_ms,
        child_asks,
        room_gen: chat.room_gen.unwrap_or(1),
        sleep_until_ms,
        woke_at_ms,
        waits_on_process,
        provider: chat.provider.clone(),
        cursor_url: chat.cursor_url.clone(),
    };
    row.revision = hash_row(&row);
    // Unchanged rows keep their Arc across snapshots (pointer-equal diffing).
    if let Some(previous) = cx.previous.and_then(|p| p.sessions.get(&chat.id))
        && previous.revision == row.revision
        && **previous == row
    {
        return previous.clone();
    }
    Arc::new(row)
}

/// Build the whole snapshot. Pure given its inputs.
pub(crate) fn derive(
    state: &WorkspaceState,
    prefs: Option<&SidebarPreferences>,
    agents: &[AgentRow],
    cx: &DeriveContext<'_>,
) -> WorkspaceSnapshot {
    let now_ms = cx.now.timestamp_millis();
    let pinned_order: &[String] = prefs.map_or(&[], |p| p.pinned_session_ids.as_slice());
    let sections: &[zeron_proto::SidebarSection] = prefs.map_or(&[], |p| p.sections.as_slice());
    let mut section_of: HashMap<&str, &str> = HashMap::new();
    for section in sections {
        for id in &section.session_ids {
            section_of.entry(id.as_str()).or_insert(section.id.as_str());
        }
    }
    let rc = RowContext {
        all_spaces: &state.spaces,
        spaces: state.spaces.iter().map(|s| (s.id.as_str(), s)).collect(),
        devices: state.devices.iter().map(|d| (d.id.as_str(), d)).collect(),
        sessions: state
            .sessions
            .iter()
            .map(|s| (s.chat_id.as_str(), s))
            .collect(),
        pinned: pinned_order.iter().map(String::as_str).collect(),
        section_of,
        asking_under: HashSet::new(),
    };
    let rc = RowContext {
        asking_under: state
            .chats
            .iter()
            .filter(|c| c.child_kind == Some(zeron_proto::ChildKind::Subagent) && !c.archived)
            .filter(|c| {
                let session = rc.sessions.get(c.id.as_str()).copied();
                zeron_proto::view::native_display_status(c, session, cx.now) == ChatIndicator::AwaitingInput
            })
            .filter_map(|c| c.parent_chat_id.as_deref())
            .collect(),
        ..rc
    };

    // Nothing outside the registry moved and the clock has not reached any
    // row's next change: a row outside `changed` is exactly its previous
    // self, no per-row check needed. Otherwise every reused row is checked
    // (`row_inputs_unchanged`) and the clock bound recomputed exactly.
    let fingerprint = inputs_fingerprint(cx);
    let settled = match (cx.previous, cx.changed) {
        (Some(previous), Some(_)) => {
            previous.inputs_fingerprint == fingerprint && now_ms < previous.rows_valid_until_ms
        }
        _ => false,
    };
    let reuse = |chat: &Chat| -> Option<Arc<SessionRow>> {
        let changed = cx.changed?;
        if changed.contains(&chat.id) {
            return None;
        }
        let previous = cx.previous?.sessions.get(&chat.id)?;
        (settled || row_inputs_unchanged(previous, chat, &rc, cx)).then(|| previous.clone())
    };
    let mut rows_valid_until_ms = if settled {
        cx.previous.map_or(i64::MAX, |p| p.rows_valid_until_ms)
    } else {
        i64::MAX
    };
    let mut built_rows = 0;
    let mut rows: HashMap<String, Arc<SessionRow>> = HashMap::with_capacity(state.chats.len());
    for chat in &state.chats {
        let (row, rebuilt) = match reuse(chat) {
            Some(row) => (row, false),
            None => {
                built_rows += 1;
                (build_row(chat, &rc, cx), true)
            }
        };
        // A rebuilt row's bound always counts; when settled the previous
        // bound still covers every reused row (a conservative minimum).
        if !settled || rebuilt {
            let session = rc.sessions.get(chat.id.as_str()).copied();
            rows_valid_until_ms = rows_valid_until_ms.min(row_until(chat, session, now_ms));
        }
        rows.insert(chat.id.clone(), row);
    }

    // Active = not archived, top-level, not an Agent's coordinator, project
    // alive (or projectless).
    let coordinators = coordinator_chat_ids(agents);
    let mut active: Vec<&Chat> = state
        .chats
        .iter()
        .filter(|c| !c.archived && c.is_top_level())
        .filter(|c| !coordinators.contains(c.id.as_str()))
        .filter(|c| {
            c.space_id
                .as_deref()
                .is_none_or(|id| rc.spaces.contains_key(id))
        })
        .collect();
    sort_recency(&mut active);
    let row = |chat: &Chat| rows[&chat.id].clone();

    // Front page.
    let active_ids: HashSet<&str> = active.iter().map(|c| c.id.as_str()).collect();
    let mut seen: HashSet<&str> = HashSet::new();
    let pinned: Vec<Arc<SessionRow>> = pinned_order
        .iter()
        .filter(|id| active_ids.contains(id.as_str()) && seen.insert(id.as_str()))
        .map(|id| rows[id].clone())
        .collect();
    let section_views: Vec<SectionView> = sections
        .iter()
        .map(|section| SectionView {
            id: section.id.clone(),
            name: section.name.clone(),
            collapsed: section.collapsed,
            // Members keep their placed order, as on desktop.
            sessions: section
                .session_ids
                .iter()
                .filter(|id| active_ids.contains(id.as_str()) && !rc.pinned.contains(id.as_str()))
                .filter(|id| rc.section_of.get(id.as_str()) == Some(&section.id.as_str()))
                .filter(|id| seen.insert(id.as_str()))
                .map(|id| rows[id].clone())
                .collect(),
        })
        .collect();
    let recent: Vec<Arc<SessionRow>> = active
        .iter()
        .filter(|c| {
            !rc.pinned.contains(c.id.as_str()) && !rc.section_of.contains_key(c.id.as_str())
        })
        .map(|c| row(c))
        .collect();

    // Projects (creation order), sessions by recency.
    let mut spaces: Vec<&Space> = state.spaces.iter().collect();
    spaces.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    let projects: Vec<ProjectView> = spaces
        .iter()
        .map(|space| {
            let sessions: Vec<Arc<SessionRow>> = active
                .iter()
                .filter(|c| c.space_id.as_deref() == Some(space.id.as_str()))
                .map(|c| row(c))
                .collect();
            let indicator = sessions
                .iter()
                .map(|r| r.indicator)
                .min_by_key(|i| attention_rank(*i))
                .unwrap_or(ChatIndicator::Idle);
            let representative = representative_space(&state.spaces, space);
            ProjectView {
                id: space.id.clone(),
                name: space.display_name().to_owned(),
                path: space.path.clone(),
                color_index: project_color_index(&representative.path),
                device_id: space.device_id.clone(),
                device_name: if is_cloud_device(&space.device_id) {
                    Some(CLOUD_NAME.to_owned())
                } else {
                    rc.devices
                        .get(space.device_id.as_str())
                        .and_then(|d| device_display_name(d))
                },
                device_online: is_cloud_device(&space.device_id)
                    || device_online(&space.device_id, cx.presence, cx.self_device_id, now_ms),
                is_cloud: is_cloud_device(&space.device_id),
                github_repo: space.github_repo.clone(),
                git_detected: space.git_detected,
                created_at_ms: space.created_at.timestamp_millis(),
                provider: space.provider.clone(),
                cursor_url: space.cursor_url.clone(),
                group_key: project_key(space),
                group_name: representative.display_name().to_owned(),
                indicator,
                unseen_count: sessions.iter().filter(|r| r.unseen).count() as u32,
                sessions,
            }
        })
        .collect();
    let projectless: Vec<Arc<SessionRow>> = active
        .iter()
        .filter(|c| c.space_id.is_none())
        .map(|c| row(c))
        .collect();

    let mut pull_requests = PullRequestGroups::default();
    for chat in &active {
        let row = row(chat);
        match row.pull_request.as_ref().map(|pr| pr.state) {
            Some(ChangeRequestState::Open) => pull_requests.open.push(row),
            Some(ChangeRequestState::Merged) => pull_requests.merged.push(row),
            Some(ChangeRequestState::Closed) => pull_requests.closed.push(row),
            None => {}
        }
    }

    let mut archived_chats: Vec<&Chat> = state
        .chats
        .iter()
        .filter(|c| c.archived && c.is_top_level())
        .collect();
    sort_recency(&mut archived_chats);
    let archived: Vec<Arc<SessionRow>> = archived_chats.iter().map(|c| row(c)).collect();

    let mut children: HashMap<String, Vec<Arc<SessionRow>>> = HashMap::new();
    let mut child_chats: Vec<&Chat> = state
        .chats
        .iter()
        .filter(|c| c.parent_chat_id.is_some())
        .collect();
    sort_recency(&mut child_chats);
    for chat in child_chats {
        if let Some(parent) = &chat.parent_chat_id {
            children.entry(parent.clone()).or_default().push(row(chat));
        }
    }

    let (cloud_machines, mut devices): (Vec<DeviceView>, Vec<DeviceView>) = state
        .devices
        .iter()
        .map(|device| DeviceView {
            id: device.id.clone(),
            name: device_display_name(device).unwrap_or_else(|| "Unknown device".to_owned()),
            platform: device.platform.clone(),
            online: device_online(&device.id, cx.presence, cx.self_device_id, now_ms),
            last_seen_ms: cx
                .presence
                .get(&device.id)
                .copied()
                .or_else(|| device.last_seen_at.map(|t| t.timestamp_millis())),
            version: device.version.clone(),
            capabilities: device.capabilities.clone(),
            is_execution_host: is_execution_host(device),
            is_self: device.id == cx.self_device_id,
            session_count: active.iter().filter(|c| c.device_id == device.id).count() as u32,
        })
        // Cloud's per-session machines aren't devices to pick or list; Cloud
        // is offered on its own.
        .partition(|device| {
            device
                .capabilities
                .iter()
                .any(|c| c == zeron_proto::CLOUD_SESSION_CAPABILITY)
        });
    devices.sort_by(|a, b| {
        b.is_execution_host
            .cmp(&a.is_execution_host)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });

    let agents = agent_views(
        agents,
        &AgentContext {
            rows: &rows,
            children: &children,
            device_name: &|id| {
                let name = devices.iter().find(|d| d.id == id).map(|d| d.name.clone());
                (
                    name,
                    device_online(id, cx.presence, cx.self_device_id, now_ms),
                )
            },
            project_name: &|id| rc.spaces.get(id).map(|s| s.display_name().to_owned()),
        },
    );

    let mut bots = state.bots.clone();
    bots.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));

    let mut snapshot = WorkspaceSnapshot {
        revision: 0,
        computed_at_ms: now_ms,
        pins_ready: prefs.is_some(),
        synced: cx.synced,
        front: FrontPage {
            pinned,
            sections: section_views,
            recent,
        },
        projects,
        projectless,
        pull_requests,
        archived,
        devices,
        agents,
        bots,
        cloud_machines,
        sessions: rows,
        children,
        content_hash: 0,
        changed_at: HashMap::new(),
        inputs_fingerprint: fingerprint,
        rows_valid_until_ms,
        built_rows,
    };
    snapshot.content_hash = snapshot_hash(&snapshot);
    snapshot
}

fn snapshot_hash(s: &WorkspaceSnapshot) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let ids = |h: &mut std::collections::hash_map::DefaultHasher, rows: &[Arc<SessionRow>]| {
        rows.len().hash(h);
        for row in rows {
            row.revision.hash(h);
        }
    };
    s.pins_ready.hash(&mut h);
    s.synced.hash(&mut h);
    ids(&mut h, &s.front.pinned);
    for section in &s.front.sections {
        section.id.hash(&mut h);
        section.name.hash(&mut h);
        section.collapsed.hash(&mut h);
        ids(&mut h, &section.sessions);
    }
    ids(&mut h, &s.front.recent);
    for project in &s.projects {
        project.id.hash(&mut h);
        project.name.hash(&mut h);
        project.path.hash(&mut h);
        project.color_index.hash(&mut h);
        project.group_key.hash(&mut h);
        project.group_name.hash(&mut h);
        project.device_name.hash(&mut h);
        project.device_online.hash(&mut h);
        project.is_cloud.hash(&mut h);
        project.github_repo.hash(&mut h);
        project.git_detected.hash(&mut h);
        project.provider.hash(&mut h);
        project.cursor_url.hash(&mut h);
        ids(&mut h, &project.sessions);
    }
    ids(&mut h, &s.projectless);
    ids(&mut h, &s.archived);
    for device in s.devices.iter().chain(&s.cloud_machines) {
        device.hash(&mut h);
    }
    for agent in &s.agents {
        agent.id.hash(&mut h);
        agent.name.hash(&mut h);
        agent.icon.hash(&mut h);
        agent.device_name.hash(&mut h);
        agent.device_online.hash(&mut h);
        agent.project_names.hash(&mut h);
        agent.status.hash(&mut h);
        serde_json::to_string(&agent.row).ok().hash(&mut h);
        ids(&mut h, &agent.workers);
    }
    for bot in &s.bots {
        serde_json::to_string(bot).ok().hash(&mut h);
    }
    // Order-independent over the map: a per-entry hash folded with a
    // commutative sum, so a 2 000-row workspace costs no sort per derive.
    let mut all = 0u64;
    for (id, row) in &s.sessions {
        let mut entry = std::collections::hash_map::DefaultHasher::new();
        id.hash(&mut entry);
        row.revision.hash(&mut entry);
        all = all.wrapping_add(entry.finish());
    }
    s.sessions.len().hash(&mut h);
    all.hash(&mut h);
    h.finish()
}

impl Hash for DeviceView {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.id.hash(h);
        self.name.hash(h);
        self.platform.hash(h);
        self.online.hash(h);
        self.version.hash(h);
        self.capabilities.hash(h);
        self.is_execution_host.hash(h);
        self.session_count.hash(h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_labels() {
        let now = 10 * 86_400_000;
        assert_eq!(relative_time_label(now - 59_000, now), "now");
        assert_eq!(relative_time_label(now + 5_000, now), "now");
        assert_eq!(relative_time_label(now - 34 * 60_000, now), "34m");
        assert_eq!(relative_time_label(now - 4 * 3_600_000 - 1, now), "4h");
        assert_eq!(relative_time_label(now - 2 * 86_400_000, now), "2d");
    }


    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            self.0 >> 33
        }

        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// A selective derive (only the changed chats rebuilt, the rest reused
    /// when `row_inputs_unchanged`) must equal a from-scratch derive after
    /// every step of a randomized sequence: row edits, session status
    /// flips near the 45 s staleness edge, presence beats and expiries,
    /// send states, PR resolutions and the clock crossing label boundaries.
    #[test]
    fn selective_derive_matches_full_derive_on_random_sequences() {
        use zeron_doc::RegistryDoc;
        use zeron_proto::{ChangeRequestSummary, Session, SessionStatus};

        fn ts(ms: i64) -> DateTime<Utc> {
            DateTime::from_timestamp_millis(ms).unwrap()
        }
        let strip = |mut s: WorkspaceSnapshot| {
            s.revision = 0;
            // The clock bound is exact on a full derive and a conservative
            // minimum on a settled one; the build count differs by design.
            s.rows_valid_until_ms = 0;
            s.built_rows = 0;
            s
        };
        for seed in 1..=10u64 {
            let mut rng = Lcg(seed);
            let mut doc = RegistryDoc::new("phone");
            for d in ["mac", "pi"] {
                doc.upsert_device(&zeron_proto::Device {
                    id: d.into(),
                    name: d.to_uppercase(),
                    platform: "macos".into(),
                    last_seen_at: None,
                    created_at: None,
                    version: None,
                    cursor_sdk_version: None,
                    capabilities: vec!["engine".into()],
                })
                .unwrap();
            }
            doc.upsert_space(&zeron_proto::Space {
                id: "sp".into(),
                device_id: "mac".into(),
                path: "/r".into(),
                name: None,
                git_detected: true,
                git_checked_at: None,
                checkout_id: None,
                repository_id: None,
                github_repo: None,
                created_at: ts(0),
                icon: None,
                ..Default::default()
            })
            .unwrap();
            let mut state = doc.read_all().unwrap();
            doc.drain_changes();
            let mut now_ms: i64 = 10 * 86_400_000;
            let mut presence: HashMap<String, i64> = HashMap::new();
            let mut send_states: HashMap<String, SendState> = HashMap::new();
            let mut forge_prs: HashMap<String, ChangeRequestSummary> = HashMap::new();
            let mut previous: Option<WorkspaceSnapshot> = None;
            let mut changed: HashSet<String> = HashSet::new();
            for step in 0..80 {
                let n = rng.below(6);
                let id = format!("c{n}");
                let dev = if n % 2 == 0 { "mac" } else { "pi" };
                match rng.below(10) {
                    0 | 1 => doc
                        .upsert_chat(&zeron_proto::Chat {
                            id: id.clone(),
                            device_id: dev.into(),
                            title: Some(format!("t{step}")),
                            archived: false,
                            cwd: None,
                            branch: None,
                            checkout_id: None,
                            source_context: None,
                            config: None,
                            next_config: None,
                            last_message_preview: Some(format!("hi  there\n{step}")),
                            last_message_author: None,
                            last_message_at: Some(ts(now_ms - rng.below(200_000) as i64)),
                            created_at: ts(now_ms - 3_600_000),
                            harness_session_id: None,
                            harness_session_cwd: None,
                            harness_session_harness: None,
                            parent_chat_id: None,
                            space_id: (n % 3 == 0).then(|| "sp".to_owned()),
                            last_seen_at: None,
                            room_gen: None,
                            child_kind: None,
                            sleep: None,
                            ..Default::default()
                        })
                        .unwrap(),
                    2 => {
                        doc.set_chat_archived(&id, step % 2 == 0).unwrap();
                    }
                    3 => {
                        doc.delete_chat(&id).unwrap();
                    }
                    4 | 5 => doc
                        .upsert_session(&Session {
                            chat_id: id.clone(),
                            device_id: dev.into(),
                            status: if rng.below(2) == 0 {
                                SessionStatus::Working
                            } else {
                                SessionStatus::Idle
                            },
                            last_completed_turn: None,
                            last_turn_outcome: None,
                            terminal_activity: None,
                            running_subagents: 0,
                            started_at: Some(ts(now_ms - 5_000)),
                            // Around the staleness edge.
                            updated_at: ts(now_ms - rng.below(60_000) as i64),
                            background_tasks: Vec::new(),
                            waiting: None,
                            blocked_on_wait: false,
                        })
                        .unwrap(),
                    6 => {
                        presence.insert(dev.into(), now_ms - rng.below(120_000) as i64);
                    }
                    7 => {
                        if rng.below(2) == 0 {
                            send_states.insert(id.clone(), SendState::Queued);
                        } else {
                            send_states.remove(&id);
                        }
                    }
                    8 => {
                        if rng.below(2) == 0 {
                            forge_prs.insert(
                                id.clone(),
                                ChangeRequestSummary {
                                    provider: "github".into(),
                                    number: step as u64,
                                    title: "t".into(),
                                    url: "u".into(),
                                    state: ChangeRequestState::Open,
                                    base_ref: "main".into(),
                                    head_ref: "x".into(),
                                    signals: None,
                                },
                            );
                        } else {
                            forge_prs.remove(&id);
                        }
                    }
                    _ => {}
                }
                now_ms += rng.below(90_000) as i64;
                let changes = doc.drain_changes();
                doc.refresh_state(&mut state, &changes).unwrap();
                changed.extend(
                    changes
                        .ids(zeron_doc::KIND_CHATS)
                        .chain(changes.ids(zeron_doc::KIND_SESSIONS))
                        .map(str::to_owned),
                );
                let cx = |previous: Option<&WorkspaceSnapshot>,
                          changed: Option<&HashSet<String>>| {
                    strip(derive(
                        &state,
                        None,
                        &[],
                        &DeriveContext {
                            self_device_id: "phone",
                            now: ts(now_ms),
                            presence: &presence,
                            change_requests: &[],
                            forge_prs: &forge_prs,
                            send_states: &send_states,
                            synced: true,
                            previous,
                            changed,
                        },
                    ))
                };
                let full = cx(None, None);
                let selective = cx(previous.as_ref(), Some(&changed));
                assert_eq!(selective, full, "seed {seed} step {step}");
                changed.clear();
                previous = Some(selective);
            }
        }
    }

    /// On a settled workspace (same device/send/PR inputs, no time-label or
    /// staleness edge crossed) a derive after one row change builds one row,
    /// and costs a fraction of a full derive.
    #[test]
    fn registry_derive_cost_tracks_the_change_not_the_workspace() {
        use crate::workspace::test_support::{chat, session, settled_registry};
        use std::time::Instant;

        let mut doc = settled_registry("phone", 2_000, 0);
        let mut state = doc.read_all().unwrap();
        doc.drain_changes();
        let now_ms: i64 = 1_000_000 + 2_000 * 1_000 + 3_600_000;
        let presence = HashMap::new();
        let send_states = HashMap::new();
        let forge_prs = HashMap::new();
        let cx = |state: &WorkspaceState,
                  previous: Option<&WorkspaceSnapshot>,
                  changed: Option<&HashSet<String>>| {
            derive(
                state,
                None,
                &[],
                &DeriveContext {
                    self_device_id: "phone",
                    now: DateTime::from_timestamp_millis(now_ms).unwrap(),
                    presence: &presence,
                    change_requests: &[],
                    forge_prs: &forge_prs,
                    send_states: &send_states,
                    synced: true,
                    previous,
                    changed,
                },
            )
        };
        let timed = |f: &dyn Fn() -> WorkspaceSnapshot| {
            let start = Instant::now();
            let out = f();
            (out, start.elapsed())
        };
        // Warm up, then time a full derive.
        let _ = cx(&state, None, None);
        let (mut full, full_time) = timed(&|| cx(&state, None, None));
        full.revision = 1;
        assert_eq!(full.built_rows, 2_000);
        assert!(
            now_ms < full.rows_valid_until_ms,
            "settled until the next hour label"
        );

        // One chat renamed and its session touched: one row rebuilt.
        let mut doc = doc;
        doc.upsert_chat(&{
            let mut c = chat("chat-1000", "Renamed");
            c.last_message_at = Some(crate::workspace::test_support::ts(
                1_000_000 + 1_000 * 1_000,
            ));
            c
        })
        .unwrap();
        doc.upsert_session(&session("chat-1000", 2_000_000))
            .unwrap();
        let changes = doc.drain_changes();
        doc.refresh_state(&mut state, &changes).unwrap();
        let changed: HashSet<String> = changes
            .ids(zeron_doc::KIND_CHATS)
            .chain(changes.ids(zeron_doc::KIND_SESSIONS))
            .map(str::to_owned)
            .collect();
        assert_eq!(changed.len(), 1);
        let (selective, selective_time) = timed(&|| cx(&state, Some(&full), Some(&changed)));
        assert_eq!(selective.built_rows, 1);
        assert_eq!(full.sessions["chat-1000"].title, "Chat 1000");
        assert_eq!(selective.sessions["chat-1000"].title, "Renamed");
        // Untouched rows are the previous `Arc`s, not rebuilt equals.
        assert!(Arc::ptr_eq(
            &selective.sessions["chat-0007"],
            &full.sessions["chat-0007"]
        ));
        eprintln!(
            "derive: full {full_time:?} ({} rows) vs one change {selective_time:?}",
            state.chats.len()
        );
        // The list assembly stays linear in the workspace (cheap, no row
        // work); the row build is what tracks the change.
        assert!(
            selective_time < full_time,
            "one change {selective_time:?} vs full {full_time:?}"
        );
    }

    #[test]
    fn cloud_projects_and_sessions_read_as_cloud_and_its_machines_arent_devices() {
        let state: WorkspaceState = serde_json::from_value(serde_json::json!({
            "devices": [
                {"id": "mac", "name": "Studio", "platform": "macos", "lastSeenAt": null},
                {"id": "cloud-s1", "name": "Cloud session", "platform": "linux",
                 "lastSeenAt": null, "capabilities": ["cloud-session"]}
            ],
            "spaces": [
                {"id": "web", "deviceId": "cloud-acct", "path": "/home/user/web",
                 "githubRepo": "acme/web", "gitDetected": true,
                 "createdAt": "2026-10-19T12:00:00Z"}
            ],
            "chats": [
                {"id": "c", "deviceId": "cloud-s1", "spaceId": "web", "archived": false,
                 "createdAt": "2026-10-19T12:00:00Z"}
            ],
            "sessions": []
        }))
        .unwrap();
        let presence = HashMap::new();
        let snapshot = derive(
            &state,
            None,
            &[],
            &DeriveContext {
                self_device_id: "phone",
                now: Utc::now(),
                presence: &presence,
                change_requests: &[],
                forge_prs: &HashMap::new(),
                send_states: &HashMap::new(),
                synced: true,
                previous: None,
                changed: None,
            },
        );
        let project = &snapshot.projects[0];
        assert!(project.is_cloud && project.device_online);
        assert_eq!(project.device_name.as_deref(), Some("Cloud"));
        let row = &project.sessions[0];
        assert!(
            row.is_cloud && row.device_online,
            "a send wakes the machine"
        );
        assert_eq!(row.device_name.as_deref(), Some("Cloud"));
        let devices: Vec<&str> = snapshot.devices.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(devices, ["mac"]);
        // Unlisted, but its chats still read what it can do.
        let machine = snapshot.device("cloud-s1").expect("a Cloud machine is still found by id");
        assert_eq!(machine.capabilities, ["cloud-session"]);
    }

    #[test]
    fn delegated_chats_join_the_spawns_with_where_and_what_they_run_on() {
        use crate::subagents::{SubagentOrigin, SubagentState, all_subagents};
        use zeron_proto::{ChildKind, Session, SessionStatus, SessionWaiting, WaitingKind, WaitingOn};
        let now = chrono::Utc::now();
        let chat = |id: &str, device: &str, parent: Option<&str>, kind: Option<ChildKind>| -> zeron_proto::Chat {
            serde_json::from_value(serde_json::json!({
                "id": id, "deviceId": device, "title": id, "archived": false,
                "parentChatId": parent, "childKind": kind, "createdAt": now,
                "config": { "harness": "codex", "model": "gpt-5", "reasoning": null, "sandbox": "workspace-write" },
            }))
            .unwrap()
        };
        let session = |id: &str, device: &str, status: SessionStatus, waiting| Session {
            last_turn_outcome: None,
            terminal_activity: None,
            last_completed_turn: None,
            chat_id: id.into(),
            device_id: device.into(),
            status,
            started_at: Some(now),
            updated_at: now,
            running_subagents: 0,
            background_tasks: Vec::new(),
            waiting,
            blocked_on_wait: false,
        };
        let device = |id: &str, name: &str| -> zeron_proto::Device {
            serde_json::from_value(serde_json::json!({ "id": id, "name": name, "platform": "macos" })).unwrap()
        };
        let mut waits_on = WaitingOn::runtime("t1", WaitingKind::SubagentChat, "Fix the parser");
        waits_on.device_id = Some("mini".into());
        waits_on.harness = Some(zeron_proto::HarnessId::Codex);
        let state = WorkspaceState {
            chats: vec![
                chat("parent", "mac", None, None),
                chat("work", "mini", Some("parent"), Some(ChildKind::Subagent)),
                chat("side", "mac", Some("parent"), Some(ChildKind::Side)),
            ],
            devices: vec![device("mac", "MacBook"), device("mini", "Mac mini")],
            sessions: vec![
                session(
                    "parent",
                    "mac",
                    SessionStatus::Idle,
                    Some(SessionWaiting { since: now, on: vec![waits_on] }),
                ),
                session("work", "mini", SessionStatus::Working, None),
            ],
            spaces: Vec::new(),
            bots: Vec::new(),
        };
        let derive = |state: &WorkspaceState| {
            super::derive(
                state,
                None,
                &[],
                &DeriveContext {
                    self_device_id: "phone",
                    now,
                    presence: &HashMap::new(),
                    change_requests: &[],
                    forge_prs: &HashMap::new(),
                    send_states: &HashMap::new(),
                    synced: true,
                    previous: None,
                    changed: None,
                },
            )
        };
        let snapshot = derive(&state);
        let row = snapshot.session("parent").unwrap();
        assert_eq!(row.indicator, ChatIndicator::Waiting);
        assert_eq!(row.waiting_on, ["Codex · Mac mini · Fix the parser"]);
        let listed = all_subagents(&[], "parent", &snapshot);
        assert_eq!(listed.len(), 1, "the person's side chat isn't one");
        assert_eq!(listed[0].state, SubagentState::Running);
        assert_eq!(
            listed[0].origin,
            SubagentOrigin::Delegated {
                chat_id: "work".into(),
                device_id: "mini".into(),
                device_name: Some("Mac mini".into()),
                harness: Some("codex".into()),
                asks: false,
            }
        );
        // It asks the person: its parent, waiting, says so.
        let mut state = state;
        state.sessions[1].status = SessionStatus::AwaitingInput;
        let snapshot = derive(&state);
        assert_eq!(snapshot.session("parent").unwrap().indicator, ChatIndicator::AwaitingInput);
        // At work, it's its own to look at first.
        state.sessions[0].status = SessionStatus::Working;
        state.sessions[0].waiting = None;
        let snapshot = derive(&state);
        assert_eq!(snapshot.session("parent").unwrap().indicator, ChatIndicator::Working);
        // Blocked on another chat mid-turn: Waiting, its turn running.
        state.sessions[0].blocked_on_wait = true;
        state.sessions[1].status = SessionStatus::Working;
        let snapshot = derive(&state);
        let row = snapshot.session("parent").unwrap();
        assert_eq!(row.indicator, ChatIndicator::Waiting);
        assert!(row.waiting_on.is_empty() && row.waiting_since_ms.is_some());
    }

    #[test]
    fn agent_coordinators_leave_the_session_lists_for_the_agents_list() {
        let now = Utc::now();
        let state: WorkspaceState = serde_json::from_value(serde_json::json!({
            "devices": [{"id": "mac", "name": "Studio", "platform": "macos", "lastSeenAt": null}],
            "spaces": [],
            "chats": [
                {"id": "coord", "deviceId": "mac", "archived": false, "createdAt": now},
                {"id": "worker-1", "deviceId": "mac", "archived": false, "createdAt": now,
                 "parentChatId": "coord"},
                {"id": "worker-2", "deviceId": "mac", "archived": false, "createdAt": now,
                 "parentChatId": "coord"},
                {"id": "old-coord", "deviceId": "mac", "archived": false, "createdAt": now},
                {"id": "plain", "deviceId": "mac", "archived": false, "createdAt": now}
            ],
            "sessions": [
                {"chatId": "worker-1", "deviceId": "mac", "status": "working",
                 "startedAt": now, "updatedAt": now}
            ]
        }))
        .unwrap();
        let agent = |id: &str, chat: &str, agent_state: &str| -> AgentRow {
            serde_json::from_value(serde_json::json!({
                "id": id, "name": id, "deviceId": "mac", "chatId": chat,
                "coordinator": {"harness": "mock", "sandbox": "workspace-write"},
                "state": agent_state, "createdAt": now,
            }))
            .unwrap()
        };
        let agents = [
            agent("ops", "coord", "active"),
            agent("retired", "old-coord", "archived"),
        ];
        let presence = HashMap::new();
        let snapshot = derive(
            &state,
            None,
            &agents,
            &DeriveContext {
                self_device_id: "mac",
                now,
                presence: &presence,
                change_requests: &[],
                forge_prs: &HashMap::new(),
                send_states: &HashMap::new(),
                synced: true,
                previous: None,
                changed: None,
            },
        );
        let recent: Vec<&str> = snapshot
            .front
            .recent
            .iter()
            .map(|r| r.id.as_str())
            .collect();
        assert!(!recent.contains(&"coord"), "{recent:?}");
        assert!(
            recent.contains(&"old-coord") && recent.contains(&"plain"),
            "an archived Agent's chat is an ordinary session: {recent:?}"
        );
        assert!(!snapshot.projectless.iter().any(|r| r.id == "coord"));
        assert!(snapshot.session("coord").is_some(), "still opens by id");
        let listed: Vec<&str> = snapshot.agents.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(listed, ["ops"]);
        let ops = &snapshot.agents[0];
        assert_eq!(ops.status_label(), "Working · 1 worker");
        assert_eq!(ops.workers.len(), 2);
        assert_eq!(ops.device_name.as_deref(), Some("Studio"));
        assert_eq!(
            snapshot.agent_for_chat("coord").map(|a| a.id.as_str()),
            Some("ops")
        );
    }
}
