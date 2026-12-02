//! Agents on this host (docs/plans/2026-10-24-agents.md).
//!
//! An Agent is a registry row ([`zeron_proto::agents::AgentRow`]) plus a home
//! folder on its host device ([`home`]). The coordinator is an ordinary chat
//! that runs in the home folder for the Agent's whole life; this module adds
//! what an ordinary chat lacks:
//!
//! - creation: the home folder, its generated instructions, the coordinator
//!   chat, and the first directive;
//! - directives: what the user tells the coordinator (a message from any
//!   client, a choice on a prompt) is appended to `directives.md` as it is
//!   delivered, once, so the record does not depend on the model keeping it;
//! - the task ledger, questions for the user ("Needs you"), and acceptance
//!   checks run in a worker's folder — on this host, or on the worker's device
//!   when the chat lives somewhere else — engine-owned, so the Board can draw
//!   them and limits hold whatever the model does;
//! - continuity: every fresh harness session of the coordinator starts with a
//!   briefing built from that state ([`brief`]), and after each coordinator
//!   turn the engine commits the home folder, nudges the coordinator to save
//!   memory when its context is nearly full, and re-briefs it when a
//!   compaction shrank it. Refresh replaces the coordinator chat and keeps
//!   the home folder; the old chat is archived by the RPC.

pub mod brief;
pub mod compact;
pub mod home;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::sync::watch;
use zeron_doc::{MessagePart, MessageRole, MessageStatus, SessionCommandPayload, SessionMessageEntry};
use zeron_proto::agent_ledger::{CheckResult, Ledger, LedgerOp, Task};
use zeron_proto::agents::{
    AgentDetail, AgentLimits, AgentPatch, AgentRow, AgentState, Autonomy, InboxItem,
    MAX_QUESTION_CHARS, MIN_PROMPT_OPTIONS, Superseded, look, prompt_options, validate_limits,
    validate_name,
};
use zeron_proto::chat_wait::TurnWatch;
use zeron_proto::{Chat, ChatConfig, RunRequest, Session};

use crate::doc_host::{DocHost, UserDelivery, UserSend};
use crate::sessions::SessionsEngine;
use crate::workspace_host::WorkspaceHost;
use crate::{EngineError, new_id};

/// Context fraction at which the coordinator is asked to save memory.
const SAVE_AT: f64 = 0.75;
/// A turn that ends below this share of the previous turn's context, from at
/// least [`COMPACTION_FLOOR`], was compacted.
const COMPACTION_RATIO: f64 = 0.6;
const COMPACTION_FLOOR: f64 = 0.4;
/// Longest an acceptance check may run.
pub(crate) const CHECK_TIMEOUT: Duration = Duration::from_secs(20 * 60);
/// How long past [`CHECK_TIMEOUT`] a caller waits so the check's own timeout
/// result can still come back across the relay.
pub(crate) const CHECK_REPLY_HEADROOM: Duration = Duration::from_secs(60);
/// Output kept from a check.
const CHECK_TAIL_CHARS: usize = 6_000;
const RECHECK_INTERVAL: Duration = Duration::from_secs(30);

/// What [`AgentHost::refresh`] did. The caller archives `previous_chat_id`
/// only after moving reply watches onto the new chat.
#[derive(Debug, Clone)]
pub struct RefreshOutcome {
    pub agent: AgentRow,
    pub previous_chat_id: String,
}

/// `CreateAgent` params.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateAgent {
    pub name: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub tint: Option<String>,
    #[serde(default)]
    pub space_ids: Vec<String>,
    pub coordinator: ChatConfig,
    #[serde(default)]
    pub worker_defaults: Option<ChatConfig>,
    #[serde(default)]
    pub autonomy: Autonomy,
    #[serde(default)]
    pub limits: Option<AgentLimits>,
    #[serde(default)]
    pub connectors: Vec<String>,
    /// The first thing to work on, sent as the coordinator's first message.
    #[serde(default)]
    pub directive: Option<String>,
}

/// Per-coordinator tracking between session-row updates.
#[derive(Default)]
struct Track {
    baseline: Option<Session>,
    watch: TurnWatch,
    last_fraction: Option<f64>,
    /// Asked to save memory since the last compaction.
    nudged: bool,
}

#[derive(Clone)]
pub struct AgentHost {
    inner: Arc<Inner>,
}

struct Inner {
    store_root: PathBuf,
    workspace: WorkspaceHost,
    doc_host: DocHost,
    sessions: SessionsEngine,
    /// Bumped when a ledger, inbox or memory file changes (WatchAgentDetail).
    changed: watch::Sender<u64>,
    /// Serialises read-modify-write of one host's agent files.
    files: Mutex<()>,
    tracks: Mutex<HashMap<String, Track>>,
    /// The settings each Agent's instructions were last generated from.
    generated: Mutex<HashMap<String, String>>,
    /// Agents whose prompts were checked against their chat since start.
    swept: Mutex<HashSet<String>>,
    /// Coordinator chats refresh replaced, keyed to the agent id. The
    /// current chat is read from the registry when something still
    /// addresses one of these.
    retired: Mutex<HashMap<String, String>>,
    /// Webhook `delivery_id`s already durably admitted in this process.
    delivered_webhooks: Mutex<HashSet<String>>,
}

fn load_retired(workspace: &WorkspaceHost) -> HashMap<String, String> {
    let mut retired = HashMap::new();
    for agent in workspace.agents() {
        for old in agent.previous_chat_ids {
            retired.insert(old, agent.id.clone());
        }
    }
    retired
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl AgentHost {
    /// Wire Agents into the engine: coordinator briefings on `sessions`, and
    /// the turn watcher on the doc host's runtime.
    pub fn attach(
        store_root: &Path,
        workspace: &WorkspaceHost,
        doc_host: &DocHost,
        sessions: &SessionsEngine,
    ) -> Self {
        let (changed, _) = watch::channel(0u64);
        let host = Self {
            inner: Arc::new(Inner {
                store_root: store_root.to_path_buf(),
                workspace: workspace.clone(),
                doc_host: doc_host.clone(),
                sessions: sessions.clone(),
                changed,
                files: Mutex::new(()),
                tracks: Mutex::new(HashMap::new()),
                generated: Mutex::new(HashMap::new()),
                swept: Mutex::new(HashSet::new()),
                retired: Mutex::new(load_retired(workspace)),
                delivered_webhooks: Mutex::new(HashSet::new()),
            }),
        };
        let redirect_inner = Arc::downgrade(&host.inner);
        doc_host.set_coordinator_redirect(Arc::new(move |chat_id| {
            let inner = redirect_inner.upgrade()?;
            let agent_id = lock(&inner.retired).get(chat_id).cloned()?;
            let agent = inner.workspace.agent(&agent_id)?;
            if agent.state == AgentState::Archived || agent.chat_id == chat_id {
                None
            } else {
                Some(agent.chat_id)
            }
        }));
        let weak = Arc::downgrade(&host.inner);
        doc_host.on_user_send(Arc::new(move |send: &UserSend<'_>| {
            if let Some(inner) = weak.upgrade() {
                AgentHost { inner }.user_sent(send);
            }
        }));
        let weak = Arc::downgrade(&host.inner);
        doc_host.on_user_delivery(Arc::new(move |delivery: &UserDelivery<'_>| {
            if let Some(inner) = weak.upgrade() {
                AgentHost { inner }.user_delivered(delivery);
            }
        }));
        let weak = Arc::downgrade(&host.inner);
        doc_host.set_task_chats(Arc::new(move || {
            weak.upgrade()
                .map(|inner| AgentHost { inner }.task_chat_sets())
                .unwrap_or_default()
        }));
        let weak = Arc::downgrade(&host.inner);
        sessions.set_agent_briefing(Arc::new(move |chat_id: &str| {
            weak.upgrade()
                .and_then(|inner| AgentHost { inner }.briefing(chat_id))
        }));
        let watcher = host.clone();
        let sessions = sessions.clone();
        let started = doc_host.spawn_agent_worker(async move {
            let rows = watcher
                .inner
                .workspace
                .merged_sessions_watch(sessions.watch_sessions());
            let agents = watcher.inner.workspace.watch_agents();
            let chats = watcher.inner.workspace.watch_chats();
            run_watcher(watcher, rows, agents, chats).await;
        });
        if !started {
            tracing::warn!("no runtime for the agent watcher; coordinator upkeep is off");
        }
        host
    }

    fn device_id(&self) -> &str {
        self.inner.doc_host.device_id()
    }

    fn scratch_root(&self) -> PathBuf {
        self.inner.sessions.scratch_root()
    }

    pub fn home(&self, agent_id: &str) -> PathBuf {
        home::home_dir(&self.inner.store_root, agent_id)
    }

    /// Why `chat_id`, which coordinates no Agent, looks as though it should:
    /// it used to, or it is a top-level chat in an Agent's home folder here
    /// (where only coordinators start) that no row names as the coordinator.
    /// For the log of the chat's MCP server, whose coordinator tools are off
    /// (`AgentForChat`).
    pub fn not_coordinator_reason(&self, chat_id: &str) -> Option<String> {
        let workspace = &self.inner.workspace;
        let agents = workspace.agents();
        if let Some(why) = zeron_proto::agents::former_coordinator(&agents, chat_id) {
            return Some(why);
        }
        let chat = workspace.chat(chat_id).ok().flatten()?;
        if chat.device_id != self.device_id() || chat.parent_chat_id.is_some() {
            return None;
        }
        let cwd = chat.cwd?;
        let id = home::agent_of(&self.inner.store_root, Path::new(&cwd))?;
        Some(match agents.iter().find(|agent| agent.id == id) {
            Some(agent) => format!(
                "it runs in the home folder of Agent {:?} ({id}), whose coordinator is chat {}",
                agent.name, agent.chat_id
            ),
            None => format!(
                "it runs in an Agent's home folder ({cwd}), but the registry has no Agent {id}"
            ),
        })
    }

    /// The Agent, if this device hosts it.
    fn hosted(&self, agent_id: &str) -> Result<AgentRow, EngineError> {
        let agent = self
            .inner
            .workspace
            .agent(agent_id)
            .ok_or_else(|| EngineError::Other(format!("no agent {agent_id}")))?;
        if agent.device_id != self.device_id() {
            return Err(EngineError::Other(format!(
                "agent {agent_id} is hosted on device {}",
                agent.device_id
            )));
        }
        Ok(agent)
    }

    pub fn watch_changes(&self) -> watch::Receiver<u64> {
        self.inner.changed.subscribe()
    }

    fn bump(&self) {
        self.inner.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    fn scope(&self, agent: &AgentRow) -> Vec<home::ScopeProject> {
        agent
            .space_ids
            .iter()
            .filter_map(|id| self.inner.workspace.space(id).ok().flatten())
            .map(|space| home::ScopeProject {
                name: space.display_name().to_owned(),
                id: space.id,
                path: space.path,
            })
            .collect()
    }

    /// Create an Agent hosted here: home folder, coordinator chat, registry
    /// row, and (with a directive) its first turn.
    pub async fn create(&self, params: CreateAgent) -> Result<AgentRow, EngineError> {
        validate_name(&params.name).map_err(EngineError::Other)?;
        let limits = params.limits.unwrap_or_default();
        validate_limits(&limits).map_err(EngineError::Other)?;
        let icon = params.icon.filter(|i| !i.trim().is_empty());
        let tint = params.tint.filter(|t| !t.trim().is_empty());
        if let Some(icon) = &icon {
            look::validate_icon(icon).map_err(EngineError::Other)?;
        }
        if let Some(tint) = &tint {
            look::validate_tint(tint).map_err(EngineError::Other)?;
        }
        for space_id in &params.space_ids {
            let space = self
                .inner
                .workspace
                .space(space_id)?
                .ok_or_else(|| EngineError::Other(format!("no project {space_id}")))?;
            if space.device_id != self.device_id() {
                return Err(EngineError::Other(format!(
                    "project {} is on another device; an Agent's projects must be on its host",
                    space.display_name()
                )));
            }
        }
        let id = new_id();
        let chat_id = new_id();
        let home = self.home(&id);
        let agent = AgentRow {
            id: id.clone(),
            name: params.name.trim().to_owned(),
            icon,
            tint,
            device_id: self.device_id().to_owned(),
            space_ids: params.space_ids,
            chat_id: chat_id.clone(),
            coordinator: params.coordinator,
            worker_defaults: params.worker_defaults,
            autonomy: params.autonomy,
            limits,
            connectors: params.connectors,
            state: AgentState::Active,
            open_questions: 0,
            home: Some(home.to_string_lossy().into_owned()),
            order_key: None,
            previous_chat_ids: Vec::new(),
            created_at: Utc::now(),
        };
        let scope = self.scope(&agent);
        {
            let (home, agent, scope) = (home.clone(), agent.clone(), scope.clone());
            blocking(move || home::create(&home, &agent, &scope)).await?;
        }
        lock(&self.inner.generated).insert(id.clone(), fingerprint(&agent, &scope));
        let workspace = &self.inner.workspace;
        workspace.create_chat(
            &chat_id,
            None,
            Some(self.device_id()),
            Some(agent.coordinator.clone()),
            Some(home.to_string_lossy().into_owned()),
        )?;
        workspace.rename_chat(&chat_id, &agent.name)?;
        workspace.upsert_agent(&agent)?;
        home::journal(&home, Utc::now(), &format!("Agent {} created", agent.name));
        if let Some(directive) = params.directive.filter(|d| !d.trim().is_empty()) {
            self.send_directive(&agent, &directive).await?;
        }
        self.bump();
        tracing::info!(agent = %id, chat = %chat_id, "agent created");
        Ok(agent)
    }

    /// Send `text` to the coordinator as the user's message. Like one they
    /// type, it is recorded as a directive when it is delivered
    /// ([`Self::user_delivered`]).
    pub async fn send_directive(&self, agent: &AgentRow, text: &str) -> Result<(), EngineError> {
        let home = self.home(&agent.id);
        let request = RunRequest {
            env: Default::default(),
            prompt: text.trim().to_owned(),
            harness: Some(agent.coordinator.harness),
            model: agent.coordinator.model.clone(),
            reasoning: agent.coordinator.reasoning,
            model_options: agent.coordinator.model_options.clone(),
            cwd: home.to_string_lossy().into_owned(),
            sandbox: agent.coordinator.sandbox,
            auto_approve: true,
            attachments: Vec::new(),
            worktree: None,
            resume: None,
            mcp: None,
            access: Default::default(),
            plan: false,
            code_mode: false,
            extra_mcp: Vec::new(),
            zeron_mcp_only: false,
        };
        self.inner.doc_host.queue_command(
            &agent.chat_id,
            SessionCommandPayload::Run {
                request,
                message_id: new_id(),
            },
        )?;
        Ok(())
    }

    /// Replace the coordinator chat. The home folder, ledger, memory and
    /// directives stay. The new chat is told to read `previous_chat_id`.
    /// Does not archive that chat: reply watches still name it until the
    /// caller moves them, and archiving drops those watches.
    pub fn refresh(&self, agent_id: &str) -> Result<RefreshOutcome, EngineError> {
        let agent = self.hosted(agent_id)?;
        if agent.state == AgentState::Archived {
            return Err(EngineError::Other(format!(
                "agent {agent_id} is archived"
            )));
        }
        let previous = agent.chat_id.clone();
        // Best effort: a wedged turn should stop. Archive also stops it.
        if let Err(err) = self.inner.doc_host.queue_command(
            &previous,
            SessionCommandPayload::Interrupt {},
        ) {
            tracing::debug!(chat = %previous, error = %err, "refresh interrupt skipped");
        }
        let chat_id = new_id();
        let home = self.home(&agent.id);
        let cwd = home.to_string_lossy().into_owned();
        let workspace = &self.inner.workspace;
        workspace.create_chat(
            &chat_id,
            None,
            Some(self.device_id()),
            Some(agent.coordinator.clone()),
            Some(cwd.clone()),
        )?;
        workspace.rename_chat(&chat_id, &agent.name)?;
        workspace.set_agent_chat(&agent.id, &chat_id);
        workspace.reparent_chats(&previous, &chat_id)?;
        lock(&self.inner.tracks).remove(&previous);
        lock(&self.inner.retired).insert(previous.clone(), agent.id.clone());
        workspace.note_retired_coordinator(&agent.id, &previous);
        // The new chat shows no prompt, so none stays open.
        self.close_prompts(&agent, |_| Some(Superseded::Refreshed));
        home::journal(
            &home,
            Utc::now(),
            &format!("Coordinator refreshed from chat {previous}"),
        );
        let request = RunRequest {
            env: Default::default(),
            prompt: brief::refresh_note(&agent.name, &previous),
            harness: Some(agent.coordinator.harness),
            model: agent.coordinator.model.clone(),
            reasoning: agent.coordinator.reasoning,
            model_options: agent.coordinator.model_options.clone(),
            cwd,
            sandbox: agent.coordinator.sandbox,
            auto_approve: true,
            attachments: Vec::new(),
            worktree: None,
            resume: None,
            mcp: None,
            access: Default::default(),
            plan: false,
            code_mode: false,
            extra_mcp: Vec::new(),
            zeron_mcp_only: false,
        };
        // The note is Zeron's, sent in the user's role: never a directive.
        let message_id = new_id();
        {
            let _guard = lock(&self.inner.files);
            if let Err(err) = home::exclude_from_directives(&home, &message_id) {
                tracing::warn!(agent = %agent.id, error = %err, "agent directive record write failed");
            }
        }
        self.inner.doc_host.queue_command(
            &chat_id,
            SessionCommandPayload::Run {
                request,
                message_id,
            },
        )?;
        self.bump();
        let agent = workspace
            .agent(&agent.id)
            .ok_or_else(|| EngineError::Other(format!("no agent {agent_id}")))?;
        tracing::info!(agent = %agent.id, from = %previous, chat = %agent.chat_id, "agent refreshed");
        Ok(RefreshOutcome {
            previous_chat_id: previous,
            agent,
        })
    }

    /// Change settings (any device's registry write; the host regenerates the
    /// instructions when it sees the change). A `state` change archives or
    /// restores the coordinator chat in the same write, and a `name` change
    /// retitles it: the Agent and its chat are one thing with one name.
    pub fn update(&self, agent_id: &str, patch: &AgentPatch) -> Result<AgentRow, EngineError> {
        patch.validate().map_err(EngineError::Other)?;
        self.inner.workspace.update_agent(agent_id, patch)?;
        self.inner
            .workspace
            .agent(agent_id)
            .ok_or_else(|| EngineError::Other(format!("no agent {agent_id}")))
    }

    pub fn detail(&self, agent_id: &str) -> Result<AgentDetail, EngineError> {
        self.hosted(agent_id)?;
        let home = self.home(agent_id);
        Ok(AgentDetail {
            ledger: home::read_ledger(&home),
            inbox: home::read_inbox(&home),
            memory_files: home::memory_files(&home),
        })
    }

    /// Apply a ledger edit. Starting an attempt is also refused past the
    /// Agent's width.
    pub fn ledger_op(&self, agent_id: &str, op: LedgerOp) -> Result<(Task, Ledger), EngineError> {
        let agent = self.hosted(agent_id)?;
        let home = self.home(agent_id);
        let _guard = lock(&self.inner.files);
        let mut ledger = home::read_ledger(&home);
        if matches!(op, LedgerOp::StartAttempt { .. })
            && ledger.running().len() as u32 >= agent.limits.width
        {
            return Err(EngineError::Other(format!(
                "{} of {} workers are running; finish or stop one first (the Agent's width limit)",
                ledger.running().len(),
                agent.limits.width
            )));
        }
        let now = Utc::now();
        let was_closed = |ledger: &Ledger, id: &str| {
            ledger.task(id).is_some_and(|task| task.status.is_closed())
        };
        let closed_before = match &op {
            LedgerOp::Update { id, .. } | LedgerOp::FinishAttempt { id, .. } => {
                was_closed(&ledger, id)
            }
            _ => false,
        };
        let applied = ledger
            .apply(op, agent.limits.attempts_per_task, now)
            .map_err(EngineError::Other)?;
        home::write_ledger(&home, &ledger)?;
        home::journal(&home, now, &applied.summary);
        drop(_guard);
        self.bump();
        let task = ledger
            .task(&applied.task_id)
            .cloned()
            .ok_or_else(|| EngineError::Other("task vanished".into()))?;
        // Done or cancelled: its workers' worktrees no longer need a build
        // cache (the worktrees and branches stay for cherry-picking), and
        // its idle workers here are archived. One mid-turn is left to finish;
        // the worktree sweep archives it once it is idle.
        if task.status.is_closed() && !closed_before {
            let workers: HashSet<String> =
                task.attempts.iter().map(|a| a.chat_id.clone()).collect();
            for chat_id in &workers {
                self.archive_idle_worker(chat_id);
            }
            self.inner.doc_host.release_worktree_targets(workers);
        }
        Ok((task, ledger))
    }

    fn archive_idle_worker(&self, chat_id: &str) {
        let Ok(Some(chat)) = self.inner.workspace.chat(chat_id) else {
            return;
        };
        if chat.archived
            || chat.device_id != self.device_id()
            || self.inner.sessions.turn_in_flight(chat_id)
        {
            return;
        }
        if let Err(err) = self.inner.workspace.set_chat_archived(chat_id, true) {
            tracing::warn!(chat = %chat_id, error = %err, "finished worker not archived");
        }
    }

    /// Worker chats of the Agents hosted here: `(open, closed_only)`. `open`
    /// work on a task not yet done or cancelled; `closed_only` only on
    /// finished tasks.
    pub(crate) fn task_chat_sets(&self) -> (HashSet<String>, HashSet<String>) {
        let mut open = HashSet::new();
        let mut closed = HashSet::new();
        let device_id = self.device_id().to_owned();
        for agent in self.inner.workspace.agents() {
            if agent.device_id != device_id {
                continue;
            }
            for task in home::read_ledger(&self.home(&agent.id)).tasks {
                let set = if task.status.is_closed() {
                    &mut closed
                } else {
                    &mut open
                };
                set.extend(task.attempts.into_iter().map(|a| a.chat_id));
            }
        }
        closed.retain(|chat| !open.contains(chat));
        (open, closed)
    }

    /// Run the task's acceptance check in its latest worker's folder and record
    /// the result. On this device the folder has to exist. On another device,
    /// [`zeron_rpc::methods::AGENT_RUN_CHECK`] runs the task's stored check
    /// there; if that device does not answer, the recorded check fails and
    /// names the device.
    pub async fn verify(&self, agent_id: &str, task_id: &str) -> Result<CheckResult, EngineError> {
        self.hosted(agent_id)?;
        let home = self.home(agent_id);
        let ledger = home::read_ledger(&home);
        let task = ledger
            .task(task_id)
            .ok_or_else(|| EngineError::Other(format!("no task {task_id}")))?;
        let command = task.check.clone().ok_or_else(|| {
            EngineError::Other(format!(
                "{task_id} has no check; add one with task_update (check: \"…\") or review the diff yourself"
            ))
        })?;
        let attempt = task
            .attempts
            .last()
            .ok_or_else(|| EngineError::Other(format!("{task_id} has no worker yet")))?;
        let chat = self
            .inner
            .workspace
            .chat(&attempt.chat_id)?
            .ok_or_else(|| EngineError::Other("the worker's chat is gone".into()))?;
        let host_device = self.device_id().to_owned();
        let stored_cwd = chat.cwd.clone().unwrap_or_default();
        // A scratch cwd is home-relative until this host expands it. Another
        // device's folder is not looked at here at all.
        let cwd_for_plan = if chat.device_id == host_device {
            local_check_cwd(chat.cwd.as_deref(), &self.scratch_root())
        } else {
            chat.cwd.clone()
        };
        let result = match plan_check(
            &host_device,
            &chat.device_id,
            &chat.id,
            cwd_for_plan.as_deref(),
            &command,
        )? {
            CheckPlan::Local { cwd } => run_check(&command, &cwd).await,
            CheckPlan::Remote(call) => {
                let device_id = call.device_id.clone();
                let params = call.params();
                self.run_remote_check(&device_id, &stored_cwd, params).await
            }
        };
        self.ledger_op(
            agent_id,
            LedgerOp::RecordCheck {
                id: task_id.to_owned(),
                check: result.clone(),
            },
        )?;
        Ok(result)
    }

    /// `AgentRunCheck` on `device_id`. A device that does not answer becomes a
    /// failed check that names it, which the caller records.
    async fn run_remote_check(
        &self,
        device_id: &str,
        cwd: &str,
        params: serde_json::Value,
    ) -> CheckResult {
        let command = params
            .get("command")
            .and_then(|value| value.as_str())
            .unwrap_or_default()
            .to_owned();
        let Some(links) = self.inner.doc_host.links() else {
            return failed_remote_check(
                &command,
                cwd,
                device_id,
                "did not answer (remote routing is not available)",
            );
        };
        let client = match links.client(device_id).await {
            Ok(client) => client,
            Err(err) => {
                return failed_remote_check(
                    &command,
                    cwd,
                    device_id,
                    &format!("did not answer ({err})"),
                );
            }
        };
        let wait = CHECK_TIMEOUT + CHECK_REPLY_HEADROOM;
        let call = client.call(zeron_rpc::methods::AGENT_RUN_CHECK, params);
        match tokio::time::timeout(wait, call).await {
            Ok(Ok(value)) => match serde_json::from_value(value) {
                Ok(result) => result,
                Err(err) => {
                    failed_remote_check(&command, cwd, device_id, &format!("bad reply: {err}"))
                }
            },
            Ok(Err(err)) => {
                let unanswered = matches!(
                    err,
                    zeron_rpc::RpcError::Transport(_) | zeron_rpc::RpcError::Closed
                );
                if unanswered {
                    links.invalidate(device_id);
                }
                let detail = if unanswered {
                    format!("did not answer ({err})")
                } else {
                    err.to_string()
                };
                failed_remote_check(&command, cwd, device_id, &detail)
            }
            Err(_) => {
                links.invalidate(device_id);
                failed_remote_check(
                    &command,
                    cwd,
                    device_id,
                    &format!("did not answer (no reply within {}s)", wait.as_secs()),
                )
            }
        }
    }

    /// Put a choice to the user. It shows in the coordinator chat at the
    /// `ask_human` call, and the Agent reads "Needs you" until it closes. A
    /// prompt still open is superseded: there is one at a time.
    pub fn ask(
        &self,
        agent_id: &str,
        question: &str,
        options: Vec<String>,
    ) -> Result<InboxItem, EngineError> {
        self.hosted(agent_id)?;
        let question = question.trim();
        if question.is_empty() || question.chars().count() > MAX_QUESTION_CHARS {
            return Err(EngineError::Other(format!(
                "a question is 1–{MAX_QUESTION_CHARS} characters"
            )));
        }
        let options = prompt_options(options).map_err(EngineError::Other)?;
        let home = self.home(agent_id);
        let item = InboxItem {
            id: new_id(),
            question: question.to_owned(),
            options,
            task_id: None,
            created_at: Utc::now(),
            answered_at: None,
            answer: None,
            superseded: None,
        };
        let open = {
            let _guard = lock(&self.inner.files);
            let mut inbox = home::read_inbox(&home);
            supersede(&mut inbox, item.created_at, |_| Some(Superseded::Question));
            inbox.push(item.clone());
            home::write_inbox(&home, &inbox)?;
            open_count(&inbox)
        };
        self.inner
            .workspace
            .set_agent_open_questions(agent_id, open);
        home::journal(
            &home,
            item.created_at,
            &format!("Asked the user: {question}"),
        );
        self.bump();
        Ok(item)
    }

    /// Close the open prompts `why` gives a reason for, and publish the
    /// count. Returns the ones closed.
    fn close_prompts(
        &self,
        agent: &AgentRow,
        why: impl Fn(&InboxItem) -> Option<Superseded>,
    ) -> Vec<InboxItem> {
        let home = self.home(&agent.id);
        let closed = {
            let _guard = lock(&self.inner.files);
            let mut inbox = home::read_inbox(&home);
            let closed = supersede(&mut inbox, Utc::now(), why);
            if closed.is_empty() && open_count(&inbox) == agent.open_questions {
                return closed;
            }
            if !closed.is_empty()
                && let Err(err) = home::write_inbox(&home, &inbox)
            {
                tracing::warn!(agent = %agent.id, error = %err, "agent inbox write failed");
                return Vec::new();
            }
            self.inner
                .workspace
                .set_agent_open_questions(&agent.id, open_count(&inbox));
            closed
        };
        for item in &closed {
            home::journal(
                &home,
                Utc::now(),
                &format!(
                    "Closed an unanswered question ({}): {}",
                    superseded_by(item.superseded),
                    item.question.lines().next().unwrap_or_default()
                ),
            );
        }
        self.bump();
        closed
    }

    /// A message the user sent a chat hosted here. To a coordinator with a
    /// prompt open, it is their reply: they have moved past the prompt.
    fn user_sent(&self, send: &UserSend<'_>) {
        let agents = self.inner.workspace.agents();
        let Some(agent) = zeron_proto::agents::agent_for_chat(&agents, send.chat_id) else {
            return;
        };
        if agent.device_id != self.device_id()
            || agent.open_questions == 0
            || !typed_by_the_user(send.text)
        {
            return;
        }
        let closed = self.close_prompts(agent, |item| {
            (item.created_at.timestamp_millis() < send.sent_at_ms).then_some(Superseded::Message)
        });
        if !closed.is_empty() {
            tracing::info!(agent = %agent.id, closed = closed.len(), "the user's message closed the agent's open question");
        }
    }

    /// A message being handed to the agent of a chat hosted here. What the
    /// user wrote to a coordinator is a directive: appended to its
    /// `directives.md` in their words, once per message, and journalled.
    ///
    /// Not recorded: a prompt of Zeron's own. One sent without a message id
    /// (a wake, a pushed reply, a context note) never arrives here; the ones
    /// this host sends with an id are accounted for by that id (the refresh
    /// note, the answer to a prompt, which [`Self::answer`] records itself).
    /// Nor a message another chat's agent sent with `send_message`: it is in
    /// the transcript, and the coordinator notes it if it takes it as an
    /// instruction. That one, and a prompt of Zeron's that waited out an
    /// engine restart in the queue, are known only by how they open
    /// ([`typed_by_the_user`]).
    fn user_delivered(&self, delivery: &UserDelivery<'_>) {
        // An archived Agent's chat is revived by the message being recorded.
        let Some(agent) = self
            .inner
            .workspace
            .agents()
            .into_iter()
            .find(|agent| agent.chat_id == delivery.chat_id && agent.device_id == self.device_id())
        else {
            return;
        };
        if !typed_by_the_user(delivery.text) {
            return;
        }
        let home = self.home(&agent.id);
        let text = home::directive_text(delivery.text, delivery.attachments);
        let now = Utc::now();
        let recorded = {
            let _guard = lock(&self.inner.files);
            home::record_directive(&home, now, delivery.message_id, &text)
        };
        match recorded {
            Ok(true) => {
                home::journal(&home, now, "Directive received");
                self.bump();
            }
            Ok(false) => {}
            Err(err) => {
                tracing::warn!(agent = %agent.id, error = %err, "agent directive write failed")
            }
        }
    }

    /// Once per engine start, per hosted Agent: close the prompts no chat
    /// can answer any more (asked before prompts were a choice shown in the
    /// chat, or left behind by a message, a newer prompt or a refresh), so
    /// an Agent stuck on "Needs you" clears.
    fn sweep_prompts(&self, agent: &AgentRow) {
        if !lock(&self.inner.swept).insert(agent.id.clone()) {
            return;
        }
        let home = self.home(&agent.id);
        let inbox = home::read_inbox(&home);
        let reasons = if inbox.iter().any(|i| i.is_open()) {
            let entries = self
                .inner
                .doc_host
                .open(&agent.chat_id)
                .ok()
                .and_then(|handle| handle.doc().read_entries().ok());
            let Some(entries) = entries else {
                // Unreadable now; a later start tries again.
                tracing::warn!(agent = %agent.id, "coordinator chat unreadable; open questions left as they are");
                return;
            };
            stale_prompts(&inbox, &entries)
        } else {
            HashMap::new()
        };
        let closed = self.close_prompts(agent, |item| reasons.get(&item.id).copied());
        for item in &closed {
            tracing::info!(
                agent = %agent.id,
                question = %item.id,
                asked = %item.created_at,
                reason = superseded_by(item.superseded),
                text = %item.question.lines().next().unwrap_or_default(),
                "closed a stale agent question"
            );
        }
    }

    /// Answer a question: recorded, and delivered to the coordinator as the
    /// user's message.
    pub fn answer(
        &self,
        agent_id: &str,
        item_id: &str,
        answer: &str,
    ) -> Result<InboxItem, EngineError> {
        let agent = self.hosted(agent_id)?;
        let answer = answer.trim();
        if answer.is_empty() {
            return Err(EngineError::Other("the answer is empty".into()));
        }
        let home = self.home(agent_id);
        // The steer below carries the answer to the coordinator; the entry in
        // directives.md is written here, under that steer's message id, so
        // its delivery adds nothing.
        let message_id = new_id();
        let item = {
            let _guard = lock(&self.inner.files);
            let mut inbox = home::read_inbox(&home);
            let item = inbox
                .iter_mut()
                .find(|i| i.id == item_id)
                .ok_or_else(|| EngineError::Other("no such question".into()))?;
            if !item.is_open() {
                return Err(EngineError::Other(
                    if item.superseded.is_some() {
                        "that question is closed: the conversation moved past it"
                    } else {
                        "that question was already answered"
                    }
                    .into(),
                ));
            }
            item.answered_at = Some(Utc::now());
            item.answer = Some(answer.to_owned());
            let item = item.clone();
            home::write_inbox(&home, &inbox)?;
            self.inner
                .workspace
                .set_agent_open_questions(agent_id, open_count(&inbox));
            if let Err(err) =
                home::record_directive(&home, Utc::now(), &message_id, &answer_directive(&item, answer))
            {
                tracing::warn!(agent = %agent_id, error = %err, "agent directive write failed");
            }
            item
        };
        home::journal(&home, Utc::now(), &format!("The user answered: {answer}"));
        // A user-authored steer: it is the user's reply, so it also cancels a
        // pending sleep like any message they type.
        self.inner.doc_host.queue_command(
            &agent.chat_id,
            SessionCommandPayload::Steer {
                prompt: format!(
                    "{ANSWER_OPENER}{}\": {answer}",
                    item.question.lines().next().unwrap_or_default()
                ),
                message_id: Some(message_id),
                interrupt: false,
            },
        )?;
        self.bump();
        Ok(item)
    }

    /// Admit an inbound webhook trigger targeting a hosted Agent.
    ///
    /// Returns `true` once the trigger is durably queued on the coordinator
    /// chat (or permanently ignored because the Agent is paused, archived, or
    /// no longer hosted here) so the device room can retire it; returns `false`
    /// only on transient local queueing failures so the room retries.
    pub fn deliver_webhook(&self, trigger: &zeron_proto::webhooks::WebhookTrigger) -> bool {
        let agent = match self.hosted(&trigger.agent_id) {
            Ok(agent) => agent,
            Err(err) => {
                tracing::warn!(
                    agent = %trigger.agent_id,
                    channel = %trigger.channel_id,
                    delivery = %trigger.delivery_id,
                    error = %err,
                    "webhook trigger dropped: target agent not hosted here"
                );
                return true;
            }
        };
        if agent.state != AgentState::Active {
            tracing::info!(
                agent = %agent.id,
                state = ?agent.state,
                channel = %trigger.channel_id,
                delivery = %trigger.delivery_id,
                "webhook trigger ignored: target agent is not active"
            );
            return true;
        }
        let msg_id = format!("wh-{}", trigger.delivery_id);
        if lock(&self.inner.delivered_webhooks).contains(&trigger.delivery_id) {
            return true;
        }
        if let Ok(handle) = self.inner.doc_host.open(&agent.chat_id) {
            let doc = handle.doc();
            let already_command = doc.read_commands().ok().is_some_and(|cmds| {
                cmds.iter().any(|c| match &c.payload {
                    SessionCommandPayload::Steer { message_id, .. } => {
                        message_id.as_deref() == Some(msg_id.as_str())
                    }
                    SessionCommandPayload::Run { message_id, .. } => message_id == &msg_id,
                    _ => false,
                })
            });
            let already_entry = doc
                .read_entries()
                .ok()
                .is_some_and(|entries| entries.iter().any(|e| e.id == msg_id));
            if already_command || already_entry {
                self.record_delivered_webhook(&trigger.delivery_id);
                return true;
            }
        }
        let prompt = zeron_proto::webhooks::webhook_trigger_prompt(trigger);
        match self.inner.doc_host.queue_command(
            &agent.chat_id,
            SessionCommandPayload::Steer {
                prompt,
                message_id: Some(msg_id),
                interrupt: false,
            },
        ) {
            Ok(_) => {
                let home = self.home(&agent.id);
                home::journal(
                    &home,
                    Utc::now(),
                    &format!("Webhook received from {}", trigger.channel_name),
                );
                self.record_delivered_webhook(&trigger.delivery_id);
                self.bump();
                tracing::info!(
                    agent = %agent.id,
                    chat = %agent.chat_id,
                    channel = %trigger.channel_id,
                    delivery = %trigger.delivery_id,
                    "webhook trigger queued for agent"
                );
                true
            }
            Err(err) => {
                tracing::warn!(
                    agent = %agent.id,
                    chat = %agent.chat_id,
                    channel = %trigger.channel_id,
                    delivery = %trigger.delivery_id,
                    error = %err,
                    "webhook trigger queueing failed; withholding ACK"
                );
                false
            }
        }
    }

    fn record_delivered_webhook(&self, delivery_id: &str) {
        let mut set = lock(&self.inner.delivered_webhooks);
        if set.len() >= 1024 {
            set.clear();
        }
        set.insert(delivery_id.to_owned());
    }

    pub fn read_memory(&self, agent_id: &str, path: &str) -> Result<String, EngineError> {
        self.hosted(agent_id)?;
        home::read_memory(&self.home(agent_id), path)
    }

    pub fn write_memory(&self, agent_id: &str, path: &str, text: &str) -> Result<(), EngineError> {
        self.hosted(agent_id)?;
        home::write_memory(&self.home(agent_id), path, text)?;
        self.bump();
        Ok(())
    }

    /// The briefing for `chat_id`'s fresh harness session, when it is the
    /// coordinator of an Agent hosted here.
    pub fn briefing(&self, chat_id: &str) -> Option<String> {
        let agents = self.inner.workspace.agents();
        let agent = zeron_proto::agents::agent_for_chat(&agents, chat_id)?;
        if agent.device_id != self.device_id() {
            return None;
        }
        let home = self.home(&agent.id);
        let state = brief::state_block(agent, &home::read_ledger(&home), &home::read_inbox(&home));
        Some(brief::briefing(agent, &home, &state))
    }

    fn state_for(&self, agent: &AgentRow) -> String {
        let home = self.home(&agent.id);
        brief::state_block(agent, &home::read_ledger(&home), &home::read_inbox(&home))
    }

    /// Repair hosted Agents whose state disagrees with their coordinator chat
    /// (an older phone that wrote only the chat's `archived` flag; a write
    /// that landed half-way). Same rule as archiving from either list
    /// ([`zeron_doc::agent_state_for_coordinator`]), applied to the registry
    /// doc itself ([`WorkspaceHost::reconcile_agent_states`]), never to the
    /// watched lists: those are published one after the other, and a pair
    /// read between the two is not a mismatch. Idempotent: a repaired pair
    /// matches on the next pass.
    fn reconcile_archived(&self) {
        match self.inner.workspace.reconcile_agent_states() {
            Ok(repairs) => {
                for repair in repairs {
                    tracing::info!(
                        agent = %repair.agent_id,
                        chat = %repair.chat_id,
                        from = ?repair.from,
                        to = ?repair.to,
                        "agent state repaired to match its coordinator chat"
                    );
                }
            }
            Err(err) => tracing::warn!(error = %err, "agent state repair failed"),
        }
    }

    /// An Agent and its coordinator chat share one name; every rename writes
    /// both. Repair the hosted pairs that disagree anyway (an older phone or
    /// engine that renamed only the chat) by retitling the chat: the Agent's
    /// name is what its row, its pane and its instructions show. Reads the
    /// doc for the same reason as [`Self::reconcile_archived`]. Idempotent.
    fn reconcile_names(&self) {
        match self.inner.workspace.reconcile_agent_names() {
            Ok(repairs) => {
                for repair in repairs {
                    tracing::info!(
                        agent = %repair.agent_id,
                        chat = %repair.chat_id,
                        "coordinator chat retitled to its agent's name"
                    );
                }
            }
            Err(err) => tracing::warn!(error = %err, "agent name repair failed"),
        }
    }

    /// One pass over the rows: per hosted coordinator, settle its turn and do
    /// the upkeep; regenerate instructions whose settings changed.
    fn upkeep(&self, agents: &[AgentRow], rows: &[Session]) {
        let now = Utc::now();
        for agent in agents
            .iter()
            .filter(|a| a.device_id == self.device_id() && a.state != AgentState::Archived)
        {
            self.sweep_prompts(agent);
            let scope = self.scope(agent);
            let print = fingerprint(agent, &scope);
            let stale = lock(&self.inner.generated).get(&agent.id) != Some(&print);
            if stale {
                let home = self.home(&agent.id);
                if home.is_dir() {
                    // A rename reaches the host as a registry change, from
                    // any device: the file still says who the Agent was.
                    let renamed_from =
                        home::instructed_name(&home).filter(|was| *was != agent.name);
                    match home::write_instructions(&home, agent, &scope) {
                        Ok(()) => {
                            if let Some(was) = renamed_from {
                                home::journal(
                                    &home,
                                    now,
                                    &format!("Renamed from {was} to {}", agent.name),
                                );
                            }
                            home::commit(&home, "Settings changed");
                            lock(&self.inner.generated).insert(agent.id.clone(), print);
                        }
                        Err(err) => {
                            tracing::warn!(agent = %agent.id, error = %err, "agent instructions write failed")
                        }
                    }
                }
            }
            let row = rows
                .iter()
                .filter(|r| r.chat_id == agent.chat_id)
                .max_by_key(|r| r.updated_at)
                .cloned();
            let ended = {
                let mut tracks = lock(&self.inner.tracks);
                let track = tracks.entry(agent.chat_id.clone()).or_default();
                if track.baseline.is_none() {
                    track.baseline = row.clone();
                    None
                } else {
                    let end = track
                        .watch
                        .observe(track.baseline.as_ref(), row.as_ref(), now);
                    if end.is_some() {
                        track.baseline = row.clone();
                        track.watch = TurnWatch::default();
                    }
                    end
                }
            };
            if ended.is_some() {
                self.after_turn(agent);
            }
        }
    }

    /// After a coordinator turn: commit the home folder, then look at the
    /// context the turn left.
    fn after_turn(&self, agent: &AgentRow) {
        let home = self.home(&agent.id);
        if home.is_dir() {
            let commit_home = home.clone();
            tokio::task::spawn_blocking(move || home::commit(&commit_home, "Coordinator turn"));
        }
        if agent.state == AgentState::Paused {
            return;
        }
        let fraction = self
            .inner
            .doc_host
            .open(&agent.chat_id)
            .ok()
            .and_then(|handle| handle.doc().context_usage())
            .and_then(|usage| usage.fraction());
        let Some(fraction) = fraction else {
            return;
        };
        let note = {
            let mut tracks = lock(&self.inner.tracks);
            let track = tracks.entry(agent.chat_id.clone()).or_default();
            let note = context_note(track, fraction);
            track.last_fraction = Some(fraction);
            note
        };
        let prompt = match note {
            Some(ContextNote::Save) => brief::save_note((fraction * 100.0).round() as u32),
            Some(ContextNote::Recover) => brief::recovery_note(agent, &self.state_for(agent)),
            None => return,
        };
        home::journal(
            &home,
            Utc::now(),
            match note {
                Some(ContextNote::Save) => {
                    "Asked the coordinator to save memory (context nearly full)"
                }
                _ => "Re-briefed the coordinator after a compaction",
            },
        );
        if let Err(err) = self.inner.doc_host.queue_command(
            &agent.chat_id,
            SessionCommandPayload::Steer {
                prompt,
                message_id: None,
                interrupt: false,
            },
        ) {
            tracing::warn!(agent = %agent.id, error = %err, "coordinator note undeliverable");
        }
    }
}

fn open_count(inbox: &[InboxItem]) -> u32 {
    inbox.iter().filter(|i| i.is_open()).count() as u32
}

/// Close every open prompt `why` gives a reason for. `answered_at` is set
/// too: clients from before prompts could be superseded read it as closed.
fn supersede(
    inbox: &mut [InboxItem],
    now: DateTime<Utc>,
    why: impl Fn(&InboxItem) -> Option<Superseded>,
) -> Vec<InboxItem> {
    let mut closed = Vec::new();
    for item in inbox.iter_mut().filter(|i| i.is_open()) {
        if let Some(reason) = why(item) {
            item.answered_at = Some(now);
            item.superseded = Some(reason);
            closed.push(item.clone());
        }
    }
    closed
}

fn superseded_by(reason: Option<Superseded>) -> &'static str {
    match reason {
        Some(Superseded::Message) => "the user sent a message after it",
        Some(Superseded::Question) => "a newer question replaced it",
        Some(Superseded::NotAChoice) => "it offered no options to choose between",
        Some(Superseded::Refreshed) => "its coordinator chat no longer shows it",
        None => "answered",
    }
}

/// Whether a user-role message is the user's own. Zeron also writes that
/// role for its notes, wakes, messages from other chats, webhook triggers,
/// and the answer to a prompt. Read from how the text opens: a message carries no author.
fn typed_by_the_user(text: &str) -> bool {
    let text = text.trim_start();
    !(text.starts_with("[Zeron")
        || text.starts_with(zeron_proto::sleep::WAKE_OPENER)
        || text.starts_with(ANSWER_OPENER)
        || zeron_proto::chat_wait::parse_routed(text).is_some()
        || zeron_proto::webhooks::webhook_message_sender(text).is_some())
}

const ANSWER_OPENER: &str = "Answer to your question \"";

/// The user's answer to a prompt, as `directives.md` keeps it.
fn answer_directive(item: &InboxItem, answer: &str) -> String {
    let question = item.question.split_whitespace().collect::<Vec<_>>().join(" ");
    if item.options.iter().any(|option| option == answer) {
        format!("Chose: \"{answer}\" for \"{question}\"")
    } else {
        format!("Answered: \"{answer}\" to \"{question}\"")
    }
}

/// The open prompts the coordinator chat can no longer answer, by id, with
/// why. `entries` is that chat's transcript.
fn stale_prompts(
    inbox: &[InboxItem],
    entries: &[SessionMessageEntry],
) -> HashMap<String, Superseded> {
    let newest = inbox
        .iter()
        .filter(|i| i.is_open())
        .max_by_key(|i| i.created_at)
        .map(|i| i.id.clone());
    let mut shown = Vec::new();
    let mut last_user_message: Option<i64> = None;
    for entry in entries {
        for part in &entry.parts {
            match part {
                MessagePart::Tool { call, output, .. } => {
                    if let Some(asked) =
                        zeron_proto::agent_messages::asked_human(call, output.as_deref())
                    {
                        shown.push(asked);
                    }
                }
                MessagePart::Text { text, .. }
                    if entry.role == MessageRole::User
                        && entry.status != Some(MessageStatus::Aborted)
                        && typed_by_the_user(text) =>
                {
                    last_user_message = last_user_message.max(Some(entry.created_at));
                }
                _ => {}
            }
        }
    }
    let mut stale = HashMap::new();
    for item in inbox.iter().filter(|i| i.is_open()) {
        let in_chat = shown.iter().any(|asked| match &asked.item_id {
            Some(id) => *id == item.id,
            None => asked.question == item.question,
        });
        let reason = if item.options.len() < MIN_PROMPT_OPTIONS {
            Superseded::NotAChoice
        } else if newest.as_deref() != Some(&item.id) {
            Superseded::Question
        } else if !in_chat {
            Superseded::Refreshed
        } else if last_user_message.is_some_and(|at| at > item.created_at.timestamp_millis()) {
            Superseded::Message
        } else {
            continue;
        };
        stale.insert(item.id.clone(), reason);
    }
    stale
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContextNote {
    Save,
    Recover,
}

/// What a turn ending at `fraction` of the context window calls for.
fn context_note(track: &mut Track, fraction: f64) -> Option<ContextNote> {
    if let Some(previous) = track.last_fraction
        && previous >= COMPACTION_FLOOR
        && fraction < previous * COMPACTION_RATIO
    {
        track.nudged = false;
        return Some(ContextNote::Recover);
    }
    if fraction >= SAVE_AT && !track.nudged {
        track.nudged = true;
        return Some(ContextNote::Save);
    }
    None
}

/// The settings the generated instructions depend on.
fn fingerprint(agent: &AgentRow, scope: &[home::ScopeProject]) -> String {
    let projects: Vec<String> = scope
        .iter()
        .map(|p| format!("{}={}@{}", p.id, p.name, p.path))
        .collect();
    format!(
        "{}|{}|{:?}|{}|{}",
        agent.name,
        projects.join(","),
        agent.autonomy,
        agent.limits.width,
        agent.limits.attempts_per_task
    )
}

async fn run_watcher(
    host: AgentHost,
    mut rows: watch::Receiver<Vec<Session>>,
    mut agents: watch::Receiver<Vec<AgentRow>>,
    mut chats: watch::Receiver<Vec<Chat>>,
) {
    loop {
        let current_rows = rows.borrow_and_update().clone();
        let current_agents = agents.borrow_and_update().clone();
        // Chats only wake the reconcile; it reads the doc.
        chats.borrow_and_update();
        host.reconcile_archived();
        host.reconcile_names();
        host.upkeep(&current_agents, &current_rows);
        tokio::select! {
            changed = rows.changed() => if changed.is_err() { return },
            changed = agents.changed() => if changed.is_err() { return },
            changed = chats.changed() => if changed.is_err() { return },
            _ = tokio::time::sleep(RECHECK_INTERVAL) => {}
        }
    }
}

/// Where an acceptance check runs.
#[derive(Debug)]
pub(crate) enum CheckPlan {
    /// `run_check` in this folder on the Agent's host.
    Local { cwd: String },
    /// `AgentRunCheck` on the worker's device. The path is not consulted.
    Remote(RemoteCheckCall),
}

/// The relay call `verify` makes for a worker hosted somewhere else.
#[derive(Debug)]
pub(crate) struct RemoteCheckCall {
    pub device_id: String,
    pub chat_id: String,
    pub command: String,
}

impl RemoteCheckCall {
    /// `{ targetDeviceId, chatId, command }` and nothing else. The target
    /// uses the chat's own cwd; a caller-supplied folder is not part of this.
    fn params(&self) -> serde_json::Value {
        serde_json::json!({
            "targetDeviceId": self.device_id,
            "chatId": self.chat_id,
            "command": self.command,
        })
    }
}

/// Local cwd that exists runs here. A worker on another device becomes a
/// remote call even when the path is missing on this machine. A local worker
/// whose cwd is missing is the existing error.
pub(crate) fn plan_check(
    host_device: &str,
    chat_device: &str,
    chat_id: &str,
    cwd: Option<&str>,
    command: &str,
) -> Result<CheckPlan, EngineError> {
    if chat_device == host_device {
        let cwd = cwd
            .map(str::trim)
            .filter(|cwd| !cwd.is_empty() && Path::new(cwd).is_dir())
            .ok_or_else(|| {
                EngineError::Other("the worker's checkout is not on this device".into())
            })?;
        return Ok(CheckPlan::Local {
            cwd: cwd.to_owned(),
        });
    }
    // Do not stat `cwd`. The folder, when there is one, is on the other machine.
    Ok(CheckPlan::Remote(RemoteCheckCall {
        device_id: chat_device.to_owned(),
        chat_id: chat_id.to_owned(),
        command: command.to_owned(),
    }))
}

/// Expand a same-device scratch cwd the way a run does. Anything else is left
/// stored, so a missing checkout still fails [`plan_check`]'s directory check.
fn local_check_cwd(cwd: Option<&str>, scratch_root: &Path) -> Option<String> {
    let cwd = cwd?;
    if zeron_proto::projectless::is_scratch_cwd(cwd) {
        crate::repos::resolve_chat_cwd(cwd, scratch_root).ok()
    } else {
        Some(cwd.to_owned())
    }
}

/// Run `command` in the folder of a chat this device hosts.
///
/// `asked_cwd`, when set, has to be that folder (stored or expanded). This is
/// the only command [`zeron_rpc::methods::AGENT_RUN_CHECK`] runs: the task's
/// stored check, in the chat's own cwd. It is not a remote shell.
pub(crate) async fn run_hosted_check(
    host_device: &str,
    chat: &Chat,
    command: &str,
    asked_cwd: Option<&str>,
    scratch_root: &Path,
) -> Result<CheckResult, EngineError> {
    if chat.device_id != host_device {
        return Err(EngineError::Other(format!(
            "chat {} is hosted on device {}, not {host_device}",
            chat.id, chat.device_id
        )));
    }
    if command.trim().is_empty() {
        return Err(EngineError::Other("the check command is empty".into()));
    }
    let stored = chat
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|cwd| !cwd.is_empty())
        .ok_or_else(|| EngineError::Other("the worker chat has no folder".into()))?;
    let resolved =
        crate::repos::resolve_chat_cwd(stored, scratch_root).map_err(EngineError::Other)?;
    if let Some(asked) = asked_cwd.map(str::trim).filter(|cwd| !cwd.is_empty())
        && asked != stored
        && asked != resolved
    {
        return Err(EngineError::Other(
            "the check only runs in the worker chat's own folder".into(),
        ));
    }
    if !Path::new(&resolved).is_dir() {
        return Err(EngineError::Other(
            "the worker's folder is not on this device".into(),
        ));
    }
    Ok(run_check(command, &resolved).await)
}

fn failed_remote_check(command: &str, cwd: &str, device_id: &str, detail: &str) -> CheckResult {
    CheckResult {
        command: command.to_owned(),
        cwd: cwd.to_owned(),
        exit_code: None,
        passed: false,
        tail: format!("device {device_id}: {detail}"),
        ran_at: Utc::now(),
        duration_ms: 0,
    }
}

/// Run `command` with `sh -c` in `cwd`, capturing the end of its output.
pub(crate) async fn run_check(command: &str, cwd: &str) -> CheckResult {
    let started = std::time::Instant::now();
    let ran_at = Utc::now();
    let mut child = tokio::process::Command::new("sh");
    child
        .arg("-c")
        .arg(format!("exec 2>&1\n{command}"))
        .current_dir(cwd)
        .envs(crate::worker_build::worker_build_env(std::path::Path::new(cwd)))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let outcome = match child.spawn() {
        Ok(child) => tokio::time::timeout(CHECK_TIMEOUT, child.wait_with_output()).await,
        Err(err) => {
            return CheckResult {
                command: command.to_owned(),
                cwd: cwd.to_owned(),
                exit_code: None,
                passed: false,
                tail: format!("could not start: {err}"),
                ran_at,
                duration_ms: started.elapsed().as_millis() as u64,
            };
        }
    };
    let (exit_code, tail) = match outcome {
        Ok(Ok(output)) => (output.status.code(), tail(&output.stdout)),
        Ok(Err(err)) => (None, format!("failed while running: {err}")),
        Err(_) => (
            None,
            format!("timed out after {} minutes", CHECK_TIMEOUT.as_secs() / 60),
        ),
    };
    CheckResult {
        command: command.to_owned(),
        cwd: cwd.to_owned(),
        exit_code,
        passed: exit_code == Some(0),
        tail,
        ran_at,
        duration_ms: started.elapsed().as_millis() as u64,
    }
}

fn tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let count = text.chars().count();
    if count <= CHECK_TAIL_CHARS {
        return text.trim_end().to_owned();
    }
    let tail: String = text.chars().skip(count - CHECK_TAIL_CHARS).collect();
    format!("[…]\n{}", tail.trim_end())
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, EngineError> + Send + 'static,
) -> Result<T, EngineError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| EngineError::Other(e.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent_row(id: &str, device: &str, chat: &str, state: AgentState) -> AgentRow {
        AgentRow {
            id: id.into(),
            name: id.into(),
            icon: None,
            tint: None,
            device_id: device.into(),
            space_ids: Vec::new(),
            chat_id: chat.into(),
            coordinator: ChatConfig {
                harness: zeron_proto::HarnessId::Mock,
                model: None,
                reasoning: None,
                model_options: Default::default(),
                sandbox: zeron_proto::SandboxLevel::WorkspaceWrite,
                access: Default::default(),
                plan: false,
            },
            worker_defaults: None,
            autonomy: Autonomy::default(),
            limits: AgentLimits::default(),
            connectors: Vec::new(),
            state,
            open_questions: 0,
            home: None,
            order_key: None,
            previous_chat_ids: Vec::new(),
            created_at: Utc::now(),
        }
    }

    fn chat_row(id: &str, archived: bool) -> Chat {
        Chat {
            id: id.into(),
            device_id: "host".into(),
            title: None,
            archived,
            cwd: None,
            branch: None,
            checkout_id: None,
            source_context: None,
            config: None,
            next_config: None,
            last_message_preview: None,
            last_message_author: None,
            last_message_at: None,
            created_at: Utc::now(),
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

    fn workspace(dir: &Path) -> WorkspaceHost {
        WorkspaceHost::open(
            Arc::new(zeron_sync::DocsStore::open(dir).unwrap()),
            crate::workspace_host::WorkspaceHostConfig {
                device_id: "host".into(),
                device_name: "Host".into(),
                platform: "macos".into(),
                org_id: "org".into(),
                user_id: "user".into(),
                edge: None,
                local_only: false,
            },
        )
        .unwrap()
    }

    fn prompt(id: &str, at: i64, options: &[&str]) -> InboxItem {
        InboxItem {
            id: id.into(),
            question: format!("{id}?"),
            options: options.iter().map(|o| (*o).to_owned()).collect(),
            task_id: None,
            created_at: DateTime::from_timestamp_millis(at).unwrap(),
            answered_at: None,
            answer: None,
            superseded: None,
        }
    }

    fn message(role: MessageRole, at: i64, parts: Vec<MessagePart>) -> SessionMessageEntry {
        SessionMessageEntry {
            id: format!("m-{at}"),
            role,
            parts,
            created_at: at,
            device_id: "host".into(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            duration_ms: None,
        }
    }

    fn said(at: i64, text: &str) -> SessionMessageEntry {
        let part = MessagePart::Text { id: "t0".into(), text: text.into() };
        message(MessageRole::User, at, vec![part])
    }

    /// The coordinator's `ask_human` call for `item`, as a transcript keeps it.
    fn asked(at: i64, item: &InboxItem, with_id: bool) -> SessionMessageEntry {
        let output = if with_id {
            zeron_proto::agent_messages::asked_reply(&item.id)
        } else {
            "{…".to_owned()
        };
        let part: MessagePart = serde_json::from_value(serde_json::json!({
            "kind": "tool",
            "id": format!("tool-{at}"),
            "call": {
                "kind": "mcp", "server": "zeron", "tool": "ask_human",
                "input": { "question": item.question, "options": item.options },
            },
            "resolved": true,
            "output": output,
        }))
        .unwrap();
        message(MessageRole::Assistant, at, vec![part])
    }

    #[test]
    fn superseding_closes_open_prompts_for_older_clients_too() {
        let mut answered = prompt("a", 10, &["Yes", "No"]);
        answered.answered_at = Some(answered.created_at);
        answered.answer = Some("Yes".into());
        let mut inbox = vec![answered.clone(), prompt("b", 20, &["Yes", "No"]), prompt("c", 30, &["Yes", "No"])];
        let now = DateTime::from_timestamp_millis(40).unwrap();
        let closed = supersede(&mut inbox, now, |item| {
            (item.id != "c").then_some(Superseded::Message)
        });
        assert_eq!(closed.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["b"]);
        assert_eq!(inbox[0], answered, "an answered prompt keeps its answer");
        assert_eq!(inbox[1].superseded, Some(Superseded::Message));
        assert_eq!(inbox[1].answered_at, Some(now), "older clients read this as closed");
        assert_eq!(inbox[1].answer, None);
        assert!(inbox[2].is_open());
        assert_eq!(open_count(&inbox), 1);
    }

    #[test]
    fn what_zeron_writes_in_the_user_role_is_not_the_user_typing() {
        let routed = zeron_proto::chat_wait::routing_header(
            "Worker (abcd1234)",
            "abcd1234-0000",
            zeron_proto::chat_wait::ReplyMode::None,
            "t-1 is done",
        );
        let webhook = zeron_proto::webhooks::webhook_message("GitHub", "ch-1", "deploy ok");
        for text in [
            routed.as_str(),
            webhook.as_str(),
            &brief::save_note(80),
            &brief::refresh_note("Release Train", "old-chat"),
            "Waking up. The timer you set has passed.",
            "Answer to your question \"Merge?\": Yes",
        ] {
            assert!(!typed_by_the_user(text), "{text}");
        }
        for text in ["Just merge it", "[wip] ship it", "answer: yes"] {
            assert!(typed_by_the_user(text), "{text}");
        }
    }

    #[test]
    fn stale_prompts_are_the_ones_the_chat_moved_past() {
        let choice = ["Merge", "Wait"];
        let reasons = |inbox: &[InboxItem], entries: &[SessionMessageEntry]| {
            let mut found: Vec<(String, Superseded)> =
                stale_prompts(inbox, entries).into_iter().collect();
            found.sort_by(|a, b| a.0.cmp(&b.0));
            found
        };
        let item = prompt("q", 100, &choice);

        // Shown in the chat and nothing after it: still the user's to answer.
        let waiting = [said(50, "Ship the fix"), asked(100, &item, true)];
        assert!(reasons(&[item.clone()], &waiting).is_empty());
        // The same when the transcript kept no id (an older engine's reply).
        assert!(reasons(&[item.clone()], &[asked(100, &item, false)]).is_empty());
        // What Zeron wrote after it is not the user moving on.
        let noted = [asked(100, &item, true), said(150, &brief::save_note(80))];
        assert!(reasons(&[item.clone()], &noted).is_empty());

        // The user wrote after it.
        let moved_on = [asked(100, &item, true), said(150, "Never mind, wait for CI")];
        assert_eq!(reasons(&[item.clone()], &moved_on), [("q".to_owned(), Superseded::Message)]);
        // A message they stopped before it was sent does not count.
        let mut unsent = said(150, "Never mi");
        unsent.status = Some(MessageStatus::Aborted);
        assert!(reasons(&[item.clone()], &[asked(100, &item, true), unsent]).is_empty());

        // No options: nothing to choose, whatever the chat says.
        let open_ended = prompt("old", 100, &[]);
        assert_eq!(
            reasons(&[open_ended.clone()], &[asked(100, &open_ended, true)]),
            [("old".to_owned(), Superseded::NotAChoice)]
        );
        // Asked in a chat this coordinator no longer has.
        assert_eq!(
            reasons(&[item.clone()], &[said(50, "Ship the fix")]),
            [("q".to_owned(), Superseded::Refreshed)]
        );
        // Only the newest stays open; answered ones are left alone.
        let mut answered = prompt("a", 10, &choice);
        answered.answered_at = Some(answered.created_at);
        let newer = prompt("r", 200, &choice);
        let both = [asked(100, &item, true), asked(200, &newer, true)];
        assert_eq!(
            reasons(&[answered, item.clone(), newer], &both),
            [("q".to_owned(), Superseded::Question)]
        );
    }

    /// Archiving or restoring an Agent writes the Agent and its chat
    /// together, but the two lists are published one after the other. The
    /// reconcile reads the doc, not the lists, so one that runs before
    /// either list is published (the watcher, woken by the first send)
    /// leaves the write alone. A chat flag written alone is still repaired.
    #[tokio::test]
    async fn the_archive_reconcile_reads_the_doc_not_the_published_lists() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = workspace(dir.path());
        workspace
            .import_chat_row(&chat_row("coord", false))
            .unwrap();
        workspace
            .upsert_agent(&agent_row("a", "host", "coord", AgentState::Active))
            .unwrap();
        let state = |state| AgentPatch {
            state: Some(state),
            ..Default::default()
        };
        let pair = |workspace: &WorkspaceHost| {
            (
                workspace.agent("a").unwrap().state,
                workspace.chat("coord").unwrap().unwrap().archived,
            )
        };

        for (to, archived) in [(AgentState::Archived, true), (AgentState::Active, false)] {
            workspace.update_agent("a", &state(to)).unwrap();
            assert!(workspace.reconcile_agent_states().unwrap().is_empty());
            assert_eq!(pair(&workspace), (to, archived));
        }

        // An older phone archives the chat alone: the Agent follows.
        workspace.set_chat_archived("coord", true).unwrap();
        let repairs = workspace.reconcile_agent_states().unwrap();
        assert_eq!(repairs.len(), 1);
        assert_eq!(
            (repairs[0].from, repairs[0].to),
            (AgentState::Active, AgentState::Archived)
        );
        assert_eq!(pair(&workspace), (AgentState::Archived, true));
        assert!(workspace.reconcile_agent_states().unwrap().is_empty());
    }

    async fn wait_for(mut predicate: impl FnMut() -> bool, what: &str) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        while !predicate() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// An Agent and its coordinator chat have one name. Renaming the Agent
    /// (its settings) or the chat (the session rename) renames both, held
    /// to what an Agent may be called; the host then rewrites who
    /// `AGENTS.md` says the coordinator is, keeps the user's notes below
    /// the marker, and journals the change. A title written alone is put
    /// back to the Agent's name.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn renaming_an_agent_retitles_its_chat_and_regenerates_its_instructions() {
        let dir = tempfile::tempdir().unwrap();
        let core = crate::EngineCore::assemble(
            dir.path(),
            Arc::new(crate::HarnessRegistry::new()),
            zeron_proto::HarnessId::Mock,
            None,
        )
        .unwrap();
        let host = core.agent_hubs.agents().unwrap().clone();
        let seed = agent_row("", "", "", AgentState::Active);
        let agent = host
            .create(CreateAgent {
                name: "Release Train".into(),
                icon: None,
                tint: None,
                space_ids: Vec::new(),
                coordinator: seed.coordinator,
                worker_defaults: None,
                autonomy: Autonomy::default(),
                limits: None,
                connectors: Vec::new(),
                directive: None,
            })
            .await
            .unwrap();
        let home = host.home(&agent.id);
        let instructions = || std::fs::read_to_string(home.join("AGENTS.md")).unwrap();
        assert!(instructions().starts_with("# You are Release Train, a Zeron Agent"));
        std::fs::write(
            home.join("AGENTS.md"),
            format!("{}\nAlways run the slow tests.\n", instructions()),
        )
        .unwrap();
        let names = || {
            let chat = core.workspace.chat(&agent.chat_id).unwrap().unwrap();
            (core.workspace.agent(&agent.id).unwrap().name, chat.title)
        };
        let both = |name: &str| (name.to_owned(), Some(name.to_owned()));
        let regenerated = |name: &'static str| {
            let instructions = &instructions;
            wait_for(
                move || instructions().starts_with(&format!("# You are {name}, a Zeron Agent")),
                name,
            )
        };

        // From the Agent: its row, its pane, its settings.
        let renamed = host
            .update(
                &agent.id,
                &AgentPatch {
                    name: Some("  Ship It ".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(renamed.name, "Ship It");
        assert_eq!(names(), both("Ship It"));
        regenerated("Ship It").await;

        // From the coordinator chat: what the session rename sends.
        let client = zeron_rpc::memory_client(core.rpc_service());
        let rename = |title: String| {
            client.call(
                zeron_rpc::methods::MUTATE,
                serde_json::json!({ "op": "renameChat", "chatId": agent.chat_id, "title": title }),
            )
        };
        rename(" Ops ".into()).await.unwrap();
        assert_eq!(names(), both("Ops"));
        regenerated("Ops").await;
        for bad in ["   ".to_owned(), "x".repeat(zeron_proto::agents::MAX_AGENT_NAME_CHARS + 1)] {
            assert!(rename(bad.clone()).await.is_err(), "{bad:?}");
            assert_eq!(names(), both("Ops"));
        }

        let text = instructions();
        assert!(text.contains("Always run the slow tests."), "{text}");
        assert_eq!(text.matches(home::KEEP_MARKER).count(), 1);
        assert!(!text.contains("Release Train"), "{text}");
        let journal: String = std::fs::read_dir(home.join("journal"))
            .unwrap()
            .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
            .collect();
        assert!(
            journal.contains("Renamed from Release Train to Ship It"),
            "{journal}"
        );
        assert!(journal.contains("Renamed from Ship It to Ops"), "{journal}");

        // An older client retitles the chat alone: the host puts it back.
        core.workspace
            .rename_chat(&agent.chat_id, "Only the chat")
            .unwrap();
        wait_for(|| names() == both("Ops"), "the title repair").await;
    }

    #[test]
    fn a_nearly_full_context_is_nudged_once_and_a_drop_reads_as_compaction() {
        let mut track = Track::default();
        assert_eq!(context_note(&mut track, 0.5), None);
        track.last_fraction = Some(0.5);
        assert_eq!(context_note(&mut track, 0.8), Some(ContextNote::Save));
        track.last_fraction = Some(0.8);
        assert_eq!(context_note(&mut track, 0.85), None, "once per cycle");
        track.last_fraction = Some(0.85);
        assert_eq!(context_note(&mut track, 0.2), Some(ContextNote::Recover));
        track.last_fraction = Some(0.2);
        assert_eq!(
            context_note(&mut track, 0.1),
            None,
            "small contexts never read as compaction"
        );
        track.last_fraction = Some(0.1);
        assert_eq!(
            context_note(&mut track, 0.9),
            Some(ContextNote::Save),
            "re-armed"
        );
    }

    #[tokio::test]
    async fn checks_report_exit_status_and_output() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_string_lossy().into_owned();
        let pass = run_check("echo ok; true", &cwd).await;
        assert!(pass.passed);
        assert_eq!(pass.tail, "ok");
        let fail = run_check("echo nope >&2; exit 3", &cwd).await;
        assert!(!fail.passed);
        assert_eq!(fail.exit_code, Some(3));
        assert_eq!(fail.tail, "nope", "stderr is captured too");
    }

    /// Local cwd runs here. A worker on another device does not need that
    /// path on this machine and becomes an AgentRunCheck call. A local worker
    /// whose cwd is missing still returns the checkout error.
    #[tokio::test]
    async fn remote_device_check() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_string_lossy().into_owned();
        let missing = dir.path().join("missing-checkout");
        assert!(!missing.exists());
        let missing = missing.to_string_lossy().into_owned();

        let plan = plan_check("host", "host", "chat-1", Some(&cwd), "echo ok; true").unwrap();
        let CheckPlan::Local { cwd: local } = &plan else {
            panic!("local cwd should run locally, got {plan:?}");
        };
        assert_eq!(local, &cwd);
        let ran = run_check("echo ok; true", local).await;
        assert!(ran.passed, "{ran:?}");
        assert_eq!(ran.tail, "ok");
        assert_eq!(ran.cwd, cwd);

        let plan = plan_check(
            "host",
            "other-device",
            "chat-9",
            Some(&missing),
            "cargo test -p parser",
        )
        .unwrap();
        let CheckPlan::Remote(call) = plan else {
            panic!("a worker on another device builds a remote call");
        };
        assert!(!Path::new(&missing).is_dir());
        assert_eq!(call.device_id, "other-device");
        assert_eq!(call.chat_id, "chat-9");
        assert_eq!(call.command, "cargo test -p parser");
        let params = call.params();
        assert_eq!(params["targetDeviceId"], "other-device");
        assert_eq!(params["chatId"], "chat-9");
        assert_eq!(params["command"], "cargo test -p parser");
        assert!(params.get("cwd").is_none(), "{params}");
        assert_eq!(params.as_object().unwrap().len(), 3, "{params}");

        let plan = plan_check("host", "other-device", "chat-9", None, "true").unwrap();
        assert!(
            matches!(plan, CheckPlan::Remote(_)),
            "no stored cwd still does not have to exist here"
        );

        let err = plan_check("host", "host", "chat-1", Some(&missing), "true").unwrap_err();
        assert_eq!(
            err.to_string(),
            "the worker's checkout is not on this device"
        );
        let err = plan_check("host", "host", "chat-1", None, "true").unwrap_err();
        assert_eq!(
            err.to_string(),
            "the worker's checkout is not on this device"
        );
    }

    /// A coordinator that reads a prompt only between turns and keeps every
    /// prompt it is given. While `hold` is set, a turn runs until `finish`.
    struct Recorder {
        prompts: Arc<Mutex<Vec<String>>>,
        hold: Arc<std::sync::atomic::AtomicBool>,
        finish: tokio::sync::broadcast::Sender<()>,
    }

    #[async_trait::async_trait]
    impl zeron_harness::Harness for Recorder {
        fn id(&self) -> zeron_proto::HarnessId {
            zeron_proto::HarnessId::Mock
        }
        fn display_name(&self) -> &str {
            "Recorder"
        }
        fn supports_steering(&self) -> bool {
            true
        }
        fn steering_mode(&self) -> zeron_proto::SteeringMode {
            zeron_proto::SteeringMode::TurnBoundary
        }
        fn reasoning_levels(&self) -> &[zeron_proto::ReasoningLevel] {
            &[]
        }
        async fn models(&self) -> Result<Vec<zeron_proto::Model>, zeron_harness::HarnessError> {
            Ok(vec![])
        }
        async fn run(
            &self,
            request: RunRequest,
            _: zeron_harness::RunControls,
        ) -> Result<
            futures::stream::BoxStream<
                'static,
                Result<zeron_proto::AgentEvent, zeron_harness::HarnessError>,
            >,
            zeron_harness::HarnessError,
        > {
            use futures::StreamExt as _;
            use zeron_proto::AgentEvent;
            let turn = {
                let mut prompts = self.prompts.lock().unwrap();
                prompts.push(request.prompt.clone());
                prompts.len()
            };
            let hold = self.hold.load(std::sync::atomic::Ordering::Acquire);
            let mut finish = self.finish.subscribe();
            let started = futures::stream::iter(vec![
                Ok(AgentEvent::SessionStarted {
                    harness: zeron_proto::HarnessId::Mock,
                    model: "m".into(),
                    tools: vec![],
                    cwd: request.cwd.clone(),
                    session_id: "coordinator".into(),
                    assistant_message_id: format!("a-{turn}"),
                }),
                Ok(AgentEvent::TextDelta { text: "ok".into() }),
            ]);
            let done = futures::stream::once(async move {
                if hold {
                    let _ = finish.recv().await;
                }
                Ok(AgentEvent::Done {
                    status: zeron_proto::DoneStatus::Completed,
                    result: None,
                    error: None,
                    session_id: Some("coordinator".into()),
                })
            });
            Ok(started.chain(done).boxed())
        }
    }

    /// An engine hosting one Agent whose coordinator is a [`Recorder`].
    struct Coordinator {
        core: crate::EngineCore,
        host: AgentHost,
        agent: AgentRow,
        home: PathBuf,
        prompts: Arc<Mutex<Vec<String>>>,
        hold: Arc<std::sync::atomic::AtomicBool>,
        finish: tokio::sync::broadcast::Sender<()>,
        dir: tempfile::TempDir,
    }

    async fn coordinator(directive: Option<&str>) -> Coordinator {
        let dir = tempfile::tempdir().unwrap();
        let prompts: Arc<Mutex<Vec<String>>> = Arc::default();
        let hold: Arc<std::sync::atomic::AtomicBool> = Arc::default();
        let (finish, _) = tokio::sync::broadcast::channel(16);
        let registry = crate::HarnessRegistry::new();
        registry.register(Arc::new(Recorder {
            prompts: prompts.clone(),
            hold: hold.clone(),
            finish: finish.clone(),
        }));
        let core = crate::EngineCore::assemble(
            &dir.path().join("data"),
            Arc::new(registry),
            zeron_proto::HarnessId::Mock,
            None,
        )
        .unwrap();
        // A run waits for the IPC port when one is expected; none is served.
        core.sessions.set_ipc_port(1);
        let host = core.agent_hubs.agents().unwrap().clone();
        let agent = host
            .create(CreateAgent {
                name: "Release Train".into(),
                icon: None,
                tint: None,
                space_ids: Vec::new(),
                coordinator: agent_row("", "", "", AgentState::Active).coordinator,
                worker_defaults: None,
                autonomy: Autonomy::default(),
                limits: None,
                connectors: Vec::new(),
                directive: directive.map(str::to_owned),
            })
            .await
            .unwrap();
        let home = host.home(&agent.id);
        Coordinator {
            core,
            host,
            agent,
            home,
            prompts,
            hold,
            finish,
            dir,
        }
    }

    impl Coordinator {
        fn chat(&self) -> String {
            self.core.workspace.agent(&self.agent.id).unwrap().chat_id
        }

        fn directives(&self) -> String {
            std::fs::read_to_string(self.home.join("directives.md")).unwrap()
        }

        /// How many dated entries `directives.md` holds.
        fn entries(&self) -> usize {
            self.directives().matches("\n## ").count()
        }

        fn journal(&self) -> String {
            let Ok(days) = std::fs::read_dir(self.home.join("journal")) else {
                return String::new();
            };
            days.map(|day| std::fs::read_to_string(day.unwrap().path()).unwrap())
                .collect()
        }

        fn request(&self, prompt: &str, attachments: Vec<String>) -> RunRequest {
            let config = &self.agent.coordinator;
            RunRequest {
                env: Default::default(),
                prompt: prompt.into(),
                harness: Some(config.harness),
                model: None,
                reasoning: None,
                model_options: Default::default(),
                cwd: self.home.to_string_lossy().into_owned(),
                sandbox: config.sandbox,
                auto_approve: true,
                attachments,
                worktree: None,
                resume: None,
                mcp: None,
                access: Default::default(),
                plan: false,
                code_mode: false,
                extra_mcp: Vec::new(),
                zeron_mcp_only: false,
            }
        }

        /// A send from a client: a Run command for `chat`.
        fn send_to(&self, chat: &str, prompt: &str, message_id: &str) {
            let payload = SessionCommandPayload::Run {
                request: self.request(prompt, Vec::new()),
                message_id: message_id.into(),
            };
            self.core.doc_host.queue_command(chat, payload).unwrap();
        }

        fn send(&self, prompt: &str, message_id: &str) {
            self.send_to(&self.chat(), prompt, message_id);
        }

        /// A steer: the user's with a message id, Zeron's own without.
        fn steer(&self, prompt: &str, message_id: Option<&str>) {
            let payload = SessionCommandPayload::Steer {
                prompt: prompt.into(),
                message_id: message_id.map(str::to_owned),
                interrupt: false,
            };
            self.core.doc_host.queue_command(&self.chat(), payload).unwrap();
        }

        /// How many of the prompts the coordinator was given hold `needle`.
        fn given(&self, needle: &str) -> usize {
            let prompts = self.prompts.lock().unwrap();
            prompts.iter().filter(|prompt| prompt.contains(needle)).count()
        }

        /// Wait until the coordinator was given `needle` `times` times and
        /// that turn is over.
        async fn delivered(&self, needle: &str, times: usize) {
            wait_for(|| self.given(needle) >= times, needle).await;
            if !self.hold.load(std::sync::atomic::Ordering::Acquire) {
                self.idle().await;
            }
        }

        async fn idle(&self) {
            let chat = self.chat();
            wait_for(
                || !self.core.sessions.turn_in_flight(&chat),
                "the coordinator to go idle",
            )
            .await;
        }

        fn queued(&self) -> usize {
            let handle = self.core.doc_host.open(&self.chat()).unwrap();
            handle.doc().read_queue().unwrap().len()
        }

        /// Start a turn that runs until [`Self::release`].
        async fn start_held_turn(&self, prompt: &str, message_id: &str) {
            self.hold.store(true, std::sync::atomic::Ordering::Release);
            self.send(prompt, message_id);
            let chat = self.chat();
            wait_for(
                || self.given(prompt) > 0 && self.core.sessions.turn_in_flight(&chat),
                "the held turn to start",
            )
            .await;
        }

        fn release(&self) {
            self.hold.store(false, std::sync::atomic::Ordering::Release);
            let _ = self.finish.send(());
        }
    }

    /// What the user sends a coordinator is a directive however it gets
    /// there: a send between turns, a steer, a message that waited in the
    /// queue (with the names of its files). Each is written once, in their
    /// words, when it is handed to the agent, and journalled.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_message_the_user_sends_an_agent_is_recorded_as_a_directive_once() {
        let c = coordinator(None).await;
        assert_eq!(c.entries(), 0, "{}", c.directives());

        c.send("Ship the parser by Friday.", "u1");
        c.delivered("Ship the parser by Friday.", 1).await;
        let stamp = Utc::now().with_timezone(&chrono::Local).format("\n## %Y-%m-%d ");
        assert!(c.directives().contains(&stamp.to_string()), "{}", c.directives());
        assert!(
            c.directives().ends_with("\n\nShip the parser by Friday.\n"),
            "{}",
            c.directives()
        );
        // The client retries the send: the same message, delivered again.
        c.send("Ship the parser by Friday.", "u1");
        c.delivered("Ship the parser by Friday.", 2).await;
        assert_eq!(c.entries(), 1, "{}", c.directives());

        // A steer with the user's message id.
        c.steer("Skip the Windows build.", Some("u2"));
        c.delivered("Skip the Windows build.", 1).await;
        assert_eq!(c.directives().matches("Skip the Windows build.").count(), 1);

        // Mid-turn, a send is held for the turn's end and a queued message
        // waits its turn: neither is a directive until the agent gets it.
        let shot = c.dir.path().join("shot.png");
        std::fs::write(&shot, b"png").unwrap();
        c.start_held_turn("Start the release.", "u3").await;
        c.send("Use the 2.4 branch.", "u4");
        wait_for(|| c.queued() == 1, "the send to be held").await;
        c.core
            .doc_host
            .queue_message(
                &c.chat(),
                "Match this layout.",
                vec![shot.to_string_lossy().into_owned()],
            )
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(c.entries(), 3, "{}", c.directives());
        c.release();
        c.delivered("Use the 2.4 branch.", 1).await;
        c.delivered("Match this layout.", 1).await;
        let directives = c.directives();
        assert_eq!(c.entries(), 5, "{directives}");
        assert_eq!(directives.matches("Use the 2.4 branch.").count(), 1, "{directives}");
        assert!(
            directives.ends_with("\n\nMatch this layout.\n\nAttachments: shot.png\n"),
            "{directives}"
        );
        assert!(!directives.contains("Attached images"), "{directives}");
        assert_eq!(c.journal().matches("Directive received").count(), 5, "{}", c.journal());

        c.core.shutdown().await;
    }

    /// Zeron writes to a coordinator in the user's role too: wakes, pushed
    /// replies, its notes. None is a directive, whether it is delivered at
    /// once or waits for the turn's end as a queue row; nor is a message
    /// another chat's agent sent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn what_zeron_and_other_agents_send_an_agent_is_not_a_directive() {
        let c = coordinator(None).await;
        let wake = format!("{} The timer you set has passed.", zeron_proto::sleep::WAKE_OPENER);
        c.steer(&wake, None);
        c.delivered("The timer you set has passed.", 1).await;
        // Nothing in the words marks this one: it has no message id.
        c.steer("Summarise what you have been doing.", None);
        c.delivered("Summarise what you have been doing.", 1).await;

        // Held for the turn's end, Zeron's prompt is a queue row like the
        // user's, and still not theirs.
        c.start_held_turn("Start the release.", "u1").await;
        c.steer("Check on the workers.", None);
        wait_for(|| c.queued() == 1, "the steer to be held").await;
        c.steer("And tag it v2.4.", Some("u2"));
        wait_for(|| c.queued() == 2, "the user's steer to be held").await;
        c.release();
        c.delivered("Check on the workers.", 1).await;
        c.delivered("And tag it v2.4.", 1).await;

        // Another chat's agent, with `send_message`: sent as a client sends.
        let routed = zeron_proto::chat_wait::routing_header(
            "Atlas (26c4d1a7)",
            "26c4d1a7-0000",
            zeron_proto::chat_wait::ReplyMode::None,
            "Rebase onto main first.",
        );
        c.send(&routed, "u3");
        c.delivered("Rebase onto main first.", 1).await;

        let directives = c.directives();
        assert_eq!(c.entries(), 2, "{directives}");
        for kept in ["Start the release.", "And tag it v2.4."] {
            assert_eq!(directives.matches(kept).count(), 1, "{directives}");
        }

        // A refresh opens the new coordinator chat with Zeron's note, sent
        // as a run with a message id.
        let old_chat = c.chat();
        c.host.refresh(&c.agent.id).unwrap();
        assert_ne!(c.chat(), old_chat);
        c.delivered("this coordinator was refreshed", 1).await;
        assert_eq!(c.directives(), directives);
        assert_eq!(c.journal().matches("Directive received").count(), 2, "{}", c.journal());
        // The new chat is the coordinator now: what the user sends it counts.
        c.send("Carry on with the release.", "u4");
        c.delivered("Carry on with the release.", 1).await;
        assert_eq!(c.entries(), 3, "{}", c.directives());

        c.core.shutdown().await;
    }

    /// The user's choice on an `ask_human` prompt is a directive: written
    /// when they make it, not again when the answer reaches the coordinator.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_answer_to_a_prompt_is_recorded_as_the_users_choice() {
        let c = coordinator(None).await;
        let item = c
            .host
            .ask(
                &c.agent.id,
                "Merge the release branch now?\nCI is green.",
                vec!["Merge".into(), "Wait for QA".into()],
            )
            .unwrap();
        c.host.answer(&c.agent.id, &item.id, "Wait for QA").unwrap();
        let entry = "\n\nChose: \"Wait for QA\" for \"Merge the release branch now? CI is green.\"\n";
        assert!(c.directives().ends_with(entry), "{}", c.directives());

        c.delivered("Answer to your question \"Merge the release branch now?\": Wait for QA", 1)
            .await;
        let directives = c.directives();
        assert_eq!(c.entries(), 1, "{directives}");
        assert!(!directives.contains(ANSWER_OPENER), "{directives}");
        let journal = c.journal();
        assert!(journal.contains("The user answered: Wait for QA"), "{journal}");
        assert!(!journal.contains("Directive received"), "{journal}");

        // An answer they typed instead of picking.
        let typed = answer_directive(&item, "Merge after 5pm");
        assert_eq!(
            typed,
            "Answered: \"Merge after 5pm\" to \"Merge the release branch now? CI is green.\""
        );

        c.core.shutdown().await;
    }

    /// The first directive, and any sent through the host, go the same way
    /// as a message the user types: recorded on delivery, not by the sender
    /// as well.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_directive_sent_through_the_host_is_recorded_once() {
        let c = coordinator(Some("  Ship the CSV parser fix.\n")).await;
        c.delivered("Ship the CSV parser fix.", 1).await;
        c.host
            .send_directive(&c.agent, "Then cut the release.")
            .await
            .unwrap();
        c.delivered("Then cut the release.", 1).await;

        let directives = c.directives();
        assert_eq!(c.entries(), 2, "{directives}");
        assert_eq!(directives.matches("Ship the CSV parser fix.").count(), 1, "{directives}");
        assert!(directives.ends_with("\n\nThen cut the release.\n"), "{directives}");
        assert_eq!(c.journal().matches("Directive received").count(), 2, "{}", c.journal());

        c.core.shutdown().await;
    }

    /// The coordinator writes its own summary when it finishes the last task:
    /// Zeron sends it no prompt when the ledger comes to rest, whether the
    /// work ends while it is idle or inside one of its turns. Only what the
    /// user wrote is a directive, and the chat stays open.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn finishing_tasks_leaves_the_coordinator_idle_without_a_summary_steer() {
        use zeron_proto::agent_ledger::TaskStatus;
        let c = coordinator(None).await;
        let apply = |op: LedgerOp| c.host.ledger_op(&c.agent.id, op).unwrap().0;
        let create = |title: &str| {
            apply(LedgerOp::Create {
                title: title.into(),
                brief: String::new(),
                acceptance: String::new(),
                check: None,
                space_id: None,
                depends_on: Vec::new(),
                owned_paths: Vec::new(),
            })
            .id
        };
        let start = |id: &str| {
            apply(LedgerOp::StartAttempt {
                id: id.into(),
                chat_id: format!("worker-{id}"),
            });
        };
        let finish = |id: &str, status: TaskStatus| {
            apply(LedgerOp::FinishAttempt {
                id: id.into(),
                status,
                outcome: None,
            });
        };
        let opener = "[Zeron: no task is running or pending.]";

        // The last worker reports while the coordinator is idle, its task
        // waiting on a review.
        let (parser, docs) = (create("parser"), create("docs"));
        start(&parser);
        start(&docs);
        finish(&parser, TaskStatus::Done);
        finish(&docs, TaskStatus::Review);
        tokio::time::sleep(Duration::from_millis(300)).await;
        c.idle().await;
        assert_eq!(c.given(opener), 0);
        assert_eq!(c.queued(), 0);

        // New work, started and finished inside one coordinator turn, and
        // the turn ending after it.
        c.start_held_turn("Now the changelog.", "u1").await;
        let changelog = create("changelog");
        start(&changelog);
        finish(&changelog, TaskStatus::Done);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(c.queued(), 0);
        c.release();
        c.idle().await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        c.idle().await;
        assert_eq!(c.given(opener), 0);
        assert_eq!(c.queued(), 0);
        assert!(!c.journal().contains("Asked the coordinator for its summary"), "{}", c.journal());
        assert!(!c.home.join(".stretch.json").exists());

        // Only what the user wrote is a directive.
        let directives = c.directives();
        assert_eq!(c.entries(), 1, "{directives}");
        assert!(directives.ends_with("\n\nNow the changelog.\n"), "{directives}");
        assert!(!directives.contains("no task is running or pending"), "{directives}");
        assert!(!directives.contains("one short summary"), "{directives}");
        assert_eq!(c.journal().matches("Directive received").count(), 1, "{}", c.journal());
        // The Agent and its chat are where the user left them.
        let agent = c.core.workspace.agent(&c.agent.id).unwrap();
        assert_eq!((agent.state, agent.chat_id.as_str()), (AgentState::Active, c.agent.chat_id.as_str()));
        assert!(!c.core.workspace.chat(&c.chat()).unwrap().unwrap().archived);

        c.core.shutdown().await;
    }

    /// Only a coordinator chat has directives: a message to any other chat
    /// on the host, a worker's included, writes nothing.
    /// A worker still mid-turn when its task finished stays open; the
    /// worktree sweep archives it later. Open tasks' workers stay open.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_worktree_sweep_archives_idle_workers_of_finished_tasks_only() {
        let c = coordinator(None).await;
        let workspace = &c.core.workspace;
        let device = c.core.device_id.clone();
        let ledger = |op| c.host.ledger_op(&c.agent.id, op).unwrap();
        let create = |title: &str| LedgerOp::Create {
            title: title.into(),
            brief: String::new(),
            acceptance: String::new(),
            check: None,
            space_id: None,
            depends_on: Vec::new(),
            owned_paths: Vec::new(),
        };
        for (task, worker) in [("t-1", "w-done"), ("t-2", "w-review")] {
            ledger(create(task));
            workspace
                .create_chat(worker, None, Some(&device), None, Some("/tmp".into()))
                .unwrap();
            ledger(LedgerOp::StartAttempt {
                id: task.into(),
                chat_id: worker.into(),
            });
        }
        ledger(LedgerOp::FinishAttempt {
            id: "t-1".into(),
            status: zeron_proto::agent_ledger::TaskStatus::Done,
            outcome: None,
        });
        ledger(LedgerOp::FinishAttempt {
            id: "t-2".into(),
            status: zeron_proto::agent_ledger::TaskStatus::Review,
            outcome: None,
        });
        let archived = |id: &str| workspace.chat(id).unwrap().unwrap().archived;
        assert!(archived("w-done"));
        assert!(!archived("w-review"));

        let (open, closed) = c.host.task_chat_sets();
        assert_eq!(open, HashSet::from(["w-review".to_owned()]));
        assert_eq!(closed, HashSet::from(["w-done".to_owned()]));

        // As though it had been mid-turn when t-1 closed.
        workspace.set_chat_archived("w-done", false).unwrap();
        c.core.doc_host.sweep_worktrees().await;
        assert!(archived("w-done"));
        assert!(!archived("w-review"));
        assert!(!archived(&c.chat()));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_message_to_a_chat_that_is_no_coordinator_is_not_recorded() {
        let c = coordinator(None).await;
        let cwd = c.dir.path().to_string_lossy().into_owned();
        c.core
            .workspace
            .create_chat(
                "plain",
                None,
                Some(&c.core.device_id),
                Some(c.agent.coordinator.clone()),
                Some(cwd.clone()),
            )
            .unwrap();
        c.core
            .workspace
            .create_chat_with_parent(
                "worker",
                None,
                Some(c.core.device_id.as_str()),
                Some(c.agent.coordinator.clone()),
                Some(cwd),
                Some(c.chat()),
            )
            .unwrap();
        // Pre-titled: the auto-titler never runs a request of its own.
        for chat in ["plain", "worker"] {
            c.core.workspace.rename_chat(chat, "Pre-titled").unwrap();
        }
        let before = (c.directives(), c.journal());

        c.send_to("plain", "Ship the parser by Friday.", "u1");
        wait_for(|| c.given("Ship the parser by Friday.") == 1, "the plain chat's turn").await;
        c.send_to("worker", "Fix the flaky test.", "u2");
        wait_for(|| c.given("Fix the flaky test.") == 1, "the worker's turn").await;
        wait_for(
            || !["plain", "worker"].iter().any(|chat| c.core.sessions.turn_in_flight(chat)),
            "both chats to go idle",
        )
        .await;

        assert_eq!((c.directives(), c.journal()), before);
        let homes = std::fs::read_dir(c.home.parent().unwrap()).unwrap().count();
        assert_eq!(homes, 1, "no home was made for either chat");

        c.core.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn webhook_wakes_active_agent_deduplicates_and_ignores_paused() {
        let c = coordinator(None).await;
        let make_trigger = |delivery_id: &str, body: &str| zeron_proto::webhooks::WebhookTrigger {
            delivery_id: delivery_id.into(),
            channel_id: "ch-github".into(),
            channel_name: "GitHub Deploys".into(),
            agent_id: c.agent.id.clone(),
            received_at_ms: 1700000000000,
            method: "POST".into(),
            content_type: Some("application/json".into()),
            headers: Default::default(),
            body: body.into(),
        };

        // Active idle coordinator wakes up on webhook, journals receipt,
        // and does NOT record it as a user directive.
        let trigger = make_trigger("deliv-1", r#"{"sha":"deadbeef"}"#);
        assert!(c.host.deliver_webhook(&trigger));
        wait_for(|| c.given("deadbeef") == 1, "webhook turn to run").await;
        c.idle().await;
        assert!(c.journal().contains("Webhook received from GitHub Deploys"), "{}", c.journal());
        assert!(!c.directives().contains("deadbeef"), "{}", c.directives());

        // Duplicate delivery_id is acknowledged idempotently without re-running.
        assert!(c.host.deliver_webhook(&trigger));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(c.given("deadbeef"), 1);

        // Paused agent acknowledges and ignores new webhook triggers.
        c.host
            .update(
                &c.agent.id,
                &AgentPatch {
                    state: Some(AgentState::Paused),
                    ..Default::default()
                },
            )
            .unwrap();
        let paused_trigger = make_trigger("deliv-2", r#"{"sha":"cafebabe"}"#);
        assert!(c.host.deliver_webhook(&paused_trigger));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(c.given("cafebabe"), 0);

        c.core.shutdown().await;
    }
}
