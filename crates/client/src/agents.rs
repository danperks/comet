//! Agents (docs/agents.md) as a viewer device shows them.
//!
//! The Agent rows come from the registry replica (kind `agents`): the
//! workspace snapshot lists the non-archived ones with a status derived from
//! their coordinator chat and its workers, and keeps their coordinator chats
//! out of the session lists. Everything else about an Agent (task ledger,
//! the decision it put to the user, memory) lives on its host device and is
//! read over the relay with the host-owned Agent RPCs while a screen shows
//! it.
//!
//! The rules match the desktop's (`crates/ui/src/agents.rs`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Value, json};
use zeron_proto::ChatIndicator;
use zeron_proto::agent_ledger::{CheckResult, Ledger, Task, TaskStatus};
use zeron_proto::agents::{AgentDetail, AgentPatch, AgentRow, AgentState};
use zeron_rpc::methods;

use crate::error::{ClientError, Result};
use crate::host_bridge::HostWatch;
use crate::{Client, SessionRow, catalog};

/// An Agent row's status in the lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AgentStatus {
    /// The coordinator's chat holds a prompt for the user: a decision it
    /// asked with `ask_human`, or its harness waiting on input.
    NeedsYou,
    Working {
        workers: u32,
    },
    Errored,
    /// The coordinator finished a turn nobody has seen yet.
    Unread,
    Paused,
    Idle,
}

impl AgentStatus {
    pub fn label(self) -> String {
        match self {
            Self::NeedsYou => "Needs you".into(),
            Self::Working { workers: 0 } => "Working".into(),
            Self::Working { workers: 1 } => "Working · 1 worker".into(),
            Self::Working { workers } => format!("Working · {workers} workers"),
            Self::Errored => "Error".into(),
            Self::Unread => "New reply".into(),
            Self::Paused => "Paused".into(),
            Self::Idle => "Idle".into(),
        }
    }
}

/// An Agent's status from its coordinator's session, its working workers
/// and its open prompt (`AgentRow::open_questions`, which the host counts
/// only while an `ask_human` decision shows in the coordinator chat). A
/// prompt outranks everything: answering is the one thing only the user can
/// do. Nothing else reads "Needs you": not a task in review, not a blocked
/// task.
pub fn agent_status(
    state: AgentState,
    coordinator: ChatIndicator,
    working_workers: u32,
    open_questions: u32,
) -> AgentStatus {
    if open_questions > 0 || coordinator == ChatIndicator::AwaitingInput {
        return AgentStatus::NeedsYou;
    }
    if coordinator == ChatIndicator::Working || working_workers > 0 {
        return AgentStatus::Working {
            workers: working_workers,
        };
    }
    if coordinator == ChatIndicator::Completed {
        return AgentStatus::Unread;
    }
    if state == AgentState::Paused {
        return AgentStatus::Paused;
    }
    if coordinator == ChatIndicator::Errored {
        return AgentStatus::Errored;
    }
    AgentStatus::Idle
}

/// Coordinator chats of non-archived Agents: listed under Agents, not in the
/// session lists. An archived Agent's chat is an ordinary chat again.
pub fn coordinator_chat_ids(agents: &[AgentRow]) -> HashSet<&str> {
    agents
        .iter()
        .filter(|agent| agent.state != AgentState::Archived)
        .map(|agent| agent.chat_id.as_str())
        .collect()
}

/// One Agent, as the lists draw it.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentView {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub tint: Option<String>,
    /// The host: coordinator, home folder and ledger live there.
    pub device_id: String,
    pub device_name: Option<String>,
    pub device_online: bool,
    /// The coordinator chat (opens in the ordinary session screen).
    pub chat_id: String,
    pub space_ids: Vec<String>,
    /// Names of the projects in scope that this device knows.
    pub project_names: Vec<String>,
    pub row: AgentRow,
    pub status: AgentStatus,
    /// Workers (side chats of the coordinator) that are working.
    pub working_workers: u32,
    /// Workers not archived.
    pub workers: Vec<Arc<SessionRow>>,
    pub harness: Option<String>,
    pub model_label: Option<String>,
    /// The coordinator's last activity, as the session rows read it.
    pub last_activity_ms: i64,
    pub time_label: String,
    pub unseen: bool,
}

impl AgentView {
    /// The status line under the Agent's name.
    pub fn status_label(&self) -> String {
        self.status.label()
    }
}

/// Inputs for [`agent_views`] that come from the snapshot being derived.
pub(crate) struct AgentContext<'a> {
    pub rows: &'a HashMap<String, Arc<SessionRow>>,
    pub children: &'a HashMap<String, Vec<Arc<SessionRow>>>,
    pub device_name: &'a dyn Fn(&str) -> (Option<String>, bool),
    pub project_name: &'a dyn Fn(&str) -> Option<String>,
}

/// The non-archived Agents, in synced order (oldest first before any reorder),
/// with their derived status.
pub(crate) fn agent_views(agents: &[AgentRow], cx: &AgentContext<'_>) -> Vec<Arc<AgentView>> {
    let mut agents: Vec<&AgentRow> = agents
        .iter()
        .filter(|agent| agent.state != AgentState::Archived)
        .collect();
    agents.sort_by(|a, b| zeron_proto::agents::cmp_agent_order(a, b));
    agents
        .into_iter()
        .map(|agent| {
            let coordinator = cx.rows.get(&agent.chat_id);
            let workers: Vec<Arc<SessionRow>> = cx
                .children
                .get(&agent.chat_id)
                .map(|rows| rows.iter().filter(|r| !r.archived).cloned().collect())
                .unwrap_or_default();
            let working = workers
                .iter()
                .filter(|r| r.indicator == ChatIndicator::Working)
                .count() as u32;
            let indicator = coordinator.map_or(ChatIndicator::Idle, |r| r.indicator);
            let harness = serde_json::to_value(agent.coordinator.harness)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned));
            let model_label = match (harness.as_deref(), agent.coordinator.model.as_deref()) {
                (Some(h), Some(m)) => Some(catalog::model_label(h, m)),
                (None, Some(m)) => Some(m.to_owned()),
                _ => None,
            };
            let (device_name, device_online) = (cx.device_name)(&agent.device_id);
            Arc::new(AgentView {
                id: agent.id.clone(),
                name: agent.name.clone(),
                icon: agent.icon.clone(),
                tint: agent.tint.clone(),
                device_id: agent.device_id.clone(),
                device_name,
                device_online,
                chat_id: agent.chat_id.clone(),
                space_ids: agent.space_ids.clone(),
                project_names: agent
                    .space_ids
                    .iter()
                    .filter_map(|id| (cx.project_name)(id))
                    .collect(),
                row: (*agent).clone(),
                status: agent_status(agent.state, indicator, working, agent.open_questions),
                working_workers: working,
                workers,
                harness,
                model_label,
                last_activity_ms: coordinator
                    .map_or(agent.created_at.timestamp_millis(), |r| r.last_activity_ms),
                time_label: coordinator
                    .map(|r| r.time_label.clone())
                    .unwrap_or_default(),
                unseen: coordinator.is_some_and(|r| r.unseen),
            })
        })
        .collect()
}

// ── Board ────────────────────────────────────────────────────────────────

/// A Board group. Verifying and Review share one: the worker is done and its
/// result is being judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BoardColumn {
    Running,
    Checking,
    Pending,
    Blocked,
    Done,
    Cancelled,
}

impl BoardColumn {
    pub const ALL: [Self; 6] = [
        Self::Running,
        Self::Checking,
        Self::Pending,
        Self::Blocked,
        Self::Done,
        Self::Cancelled,
    ];

    pub fn of(status: TaskStatus) -> Self {
        match status {
            TaskStatus::Running => Self::Running,
            TaskStatus::Verifying | TaskStatus::Review => Self::Checking,
            TaskStatus::Pending => Self::Pending,
            TaskStatus::Blocked => Self::Blocked,
            TaskStatus::Done => Self::Done,
            TaskStatus::Cancelled => Self::Cancelled,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Checking => "Verifying / Review",
            Self::Pending => "Pending",
            Self::Blocked => "Blocked",
            Self::Done => "Done",
            Self::Cancelled => "Cancelled",
        }
    }
}

/// The newest acceptance check run for `task`, across its attempts.
pub fn latest_check(task: &Task) -> Option<&CheckResult> {
    task.attempts
        .iter()
        .rev()
        .find_map(|attempt| attempt.check.as_ref())
}

/// The chat a task links to: the live worker, else the last one.
pub fn worker_chat(task: &Task) -> Option<(&str, bool)> {
    if let Some(live) = task.live_attempt() {
        return Some((live.chat_id.as_str(), true));
    }
    task.attempts
        .last()
        .map(|attempt| (attempt.chat_id.as_str(), false))
}

/// "Attempt 2 of 3", once a worker has started on the task.
pub fn attempt_label(task: &Task, attempts_per_task: u32) -> Option<String> {
    let n = task.attempts.len();
    (n > 0).then(|| format!("Attempt {n} of {}", attempts_per_task.max(n as u32)))
}

/// One task on the Board.
#[derive(Debug, Clone, PartialEq)]
pub struct BoardTask {
    pub id: String,
    pub title: String,
    pub status: TaskStatus,
    pub attempt_label: Option<String>,
    /// The latest acceptance check: passed, and "Check passed" / "Check
    /// failed (exit 1)".
    pub check: Option<(bool, String)>,
    /// The live worker's chat (or the last worker's when none is live).
    pub worker_chat_id: Option<String>,
    pub worker_live: bool,
    /// The worker chat's row, when this device has it.
    pub worker: Option<Arc<SessionRow>>,
    pub notes: String,
    pub pr_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BoardGroup {
    pub column: BoardColumn,
    pub label: String,
    pub tasks: Vec<BoardTask>,
}

fn check_line(check: &CheckResult) -> String {
    match (check.passed, check.exit_code) {
        (true, _) => "Check passed".to_owned(),
        (false, Some(code)) => format!("Check failed (exit {code})"),
        (false, None) => "Check didn't finish".to_owned(),
    }
}

/// The Board: non-empty groups in [`BoardColumn::ALL`] order, tasks in
/// ledger (creation) order within each. `worker_row` finds a worker chat's
/// row.
pub fn board(
    ledger: &Ledger,
    attempts_per_task: u32,
    worker_row: impl Fn(&str) -> Option<Arc<SessionRow>>,
) -> Vec<BoardGroup> {
    BoardColumn::ALL
        .into_iter()
        .filter_map(|column| {
            let tasks: Vec<BoardTask> = ledger
                .tasks
                .iter()
                .filter(|task| BoardColumn::of(task.status) == column)
                .map(|task| {
                    let worker = worker_chat(task);
                    BoardTask {
                        id: task.id.clone(),
                        title: task.title.clone(),
                        status: task.status,
                        attempt_label: attempt_label(task, attempts_per_task),
                        check: latest_check(task).map(|c| (c.passed, check_line(c))),
                        worker_chat_id: worker.map(|(id, _)| id.to_owned()),
                        worker_live: worker.is_some_and(|(_, live)| live),
                        worker: worker.and_then(|(id, _)| worker_row(id)),
                        notes: task.notes.clone(),
                        pr_url: task.pr_url.clone(),
                    }
                })
                .collect();
            (!tasks.is_empty()).then(|| BoardGroup {
                column,
                label: column.label().to_owned(),
                tasks,
            })
        })
        .collect()
}

/// Everything the Agent screen shows from the host.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentDetailView {
    pub board: Vec<BoardGroup>,
    pub memory_files: Vec<String>,
}

// ── Host calls ───────────────────────────────────────────────────────────

fn agent_params(agent_id: &str) -> Value {
    json!({ "agentId": agent_id })
}

fn parse<T: serde::de::DeserializeOwned>(value: Value, what: &str) -> Result<T> {
    serde_json::from_value(value).map_err(|e| ClientError::Internal(format!("{what}: {e}")))
}

impl Client {
    /// The Agent `agent_id`, archived or not, from the registry replica.
    pub fn agent(&self, agent_id: &str) -> Option<AgentRow> {
        self.inner
            .workspace
            .agents()
            .iter()
            .find(|agent| agent.id == agent_id)
            .cloned()
    }

    /// The non-archived Agent whose coordinator is `chat_id`.
    pub fn agent_for_chat(&self, chat_id: &str) -> Option<AgentRow> {
        zeron_proto::agents::agent_for_chat(&self.inner.workspace.agents(), chat_id).cloned()
    }

    fn agent_host(&self, agent_id: &str) -> Result<String> {
        self.agent(agent_id)
            .map(|agent| agent.device_id)
            .ok_or_else(|| ClientError::NotFound(format!("agent {agent_id}")))
    }

    /// The Agent screen's view of a host frame, with worker rows from the
    /// current snapshot.
    pub fn agent_detail_view(&self, agent_id: &str, detail: &AgentDetail) -> AgentDetailView {
        let attempts = self
            .agent(agent_id)
            .map_or(zeron_proto::agents::AgentLimits::default(), |a| a.limits)
            .attempts_per_task;
        let workspace = self.workspace();
        AgentDetailView {
            board: board(&detail.ledger, attempts, |id| {
                workspace.session(id).cloned()
            }),
            memory_files: detail.memory_files.clone(),
        }
    }

    /// `AgentDetail` from the Agent's host.
    pub async fn agent_detail(&self, agent_id: &str) -> Result<AgentDetail> {
        let host = self.agent_host(agent_id)?;
        let reply = self
            .host_call(&host, methods::AGENT_DETAIL, agent_params(agent_id))
            .await?;
        parse(reply, "AgentDetail")
    }

    /// Follow `WatchAgentDetail` on the Agent's host: a frame per ledger,
    /// inbox or memory change. Frames that don't parse are skipped.
    pub async fn watch_agent_detail<F, E>(
        &self,
        agent_id: &str,
        mut on_detail: F,
        on_end: E,
    ) -> Result<HostWatch>
    where
        F: FnMut(AgentDetail) + Send + 'static,
        E: FnOnce() + Send + 'static,
    {
        let host = self.agent_host(agent_id)?;
        self.host_watch(
            &host,
            methods::WATCH_AGENT_DETAIL,
            agent_params(agent_id),
            move |frame| match serde_json::from_value(frame) {
                Ok(detail) => on_detail(detail),
                Err(err) => tracing::debug!(error = %err, "unreadable agent detail frame"),
            },
            on_end,
        )
        .await
    }

    /// Answer the coordinator's open prompt (an option, or typed text); the
    /// host delivers it to the coordinator as the user's message. Refused
    /// once the prompt is closed.
    pub async fn answer_agent(&self, agent_id: &str, item_id: &str, answer: &str) -> Result<()> {
        let answer = answer.trim();
        if answer.is_empty() {
            return Err(ClientError::InvalidArgument("the answer is empty".into()));
        }
        let host = self.agent_host(agent_id)?;
        self.host_call(
            &host,
            methods::AGENT_ANSWER,
            json!({ "agentId": agent_id, "itemId": item_id, "answer": answer }),
        )
        .await?;
        Ok(())
    }

    /// Send the coordinator a directive (recorded in its home folder).
    pub async fn agent_directive(&self, agent_id: &str, text: &str) -> Result<()> {
        let host = self.agent_host(agent_id)?;
        self.host_call(
            &host,
            methods::AGENT_DIRECTIVE,
            json!({ "agentId": agent_id, "text": text }),
        )
        .await?;
        Ok(())
    }

    /// One memory file's text (`path` from [`AgentDetail::memory_files`]).
    pub async fn read_agent_memory(&self, agent_id: &str, path: &str) -> Result<String> {
        let host = self.agent_host(agent_id)?;
        let reply = self
            .host_call(
                &host,
                methods::READ_AGENT_MEMORY,
                json!({ "agentId": agent_id, "path": path }),
            )
            .await?;
        Ok(reply["text"].as_str().unwrap_or_default().to_owned())
    }

    /// Change an Agent's settings. Sent to its host (any engine can write
    /// the registry row; the host is the one that surely has it).
    pub async fn update_agent(&self, agent_id: &str, patch: &AgentPatch) -> Result<AgentRow> {
        patch.validate().map_err(ClientError::InvalidArgument)?;
        let host = self.agent_host(agent_id)?;
        let reply = self
            .host_call(
                &host,
                methods::UPDATE_AGENT,
                json!({ "agentId": agent_id, "patch": patch }),
            )
            .await?;
        parse(reply, "UpdateAgent")
    }

    /// Create an Agent on `device_id`, which must host every project in
    /// `params.spaceIds` (`CreateAgent`).
    pub async fn create_agent(&self, device_id: &str, params: Value) -> Result<AgentRow> {
        let reply = self
            .host_call(device_id, methods::CREATE_AGENT, params)
            .await?;
        parse(reply, "CreateAgent")
    }

    /// Reorder non-archived Agents via a direct registry CRDT write (instant
    /// local update + sync via `RegistryRoom`, works even if hosts are offline).
    pub fn reorder_agents(&self, agent_ids: &[String]) -> Result<()> {
        self.inner
            .registry_write(|doc| doc.reorder_agents(agent_ids))
    }
}

/// `CreateAgent` params for a New Agent form.
pub fn create_agent_params(
    name: &str,
    space_ids: &[String],
    coordinator: &zeron_proto::ChatConfig,
    autonomy: zeron_proto::agents::Autonomy,
    directive: &str,
) -> Result<Value> {
    zeron_proto::agents::validate_name(name).map_err(ClientError::InvalidArgument)?;
    let mut params = json!({
        "name": name.trim(),
        "spaceIds": space_ids,
        "coordinator": coordinator,
        "autonomy": autonomy,
    });
    let directive = directive.trim();
    if !directive.is_empty() {
        params["directive"] = directive.into();
    }
    Ok(params)
}

/// Add an icon and tint (`look`) to [`create_agent_params`]' params. Blank
/// values are left out.
pub fn set_agent_look(params: &mut Value, icon: Option<&str>, tint: Option<&str>) -> Result<()> {
    use zeron_proto::agents::look;
    if let Some(icon) = icon.map(str::trim).filter(|icon| !icon.is_empty()) {
        look::validate_icon(icon).map_err(ClientError::InvalidArgument)?;
        params["icon"] = icon.into();
    }
    if let Some(tint) = tint.map(str::trim).filter(|tint| !tint.is_empty()) {
        look::validate_tint(tint).map_err(ClientError::InvalidArgument)?;
        params["tint"] = tint.into();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use zeron_proto::agent_ledger::Attempt;
    use zeron_proto::agents::{AgentLimits, Autonomy, MAX_AGENT_NAME_CHARS};
    use zeron_proto::{ChatConfig, HarnessId, SandboxLevel};

    use super::*;

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_790_000_000 + secs, 0).unwrap()
    }

    fn config() -> ChatConfig {
        ChatConfig {
            harness: HarnessId::Mock,
            model: None,
            reasoning: None,
            model_options: Default::default(),
            sandbox: SandboxLevel::WorkspaceWrite,
            access: Default::default(),
            plan: false,
        }
    }

    pub(crate) fn agent(id: &str, created: i64, state: AgentState) -> AgentRow {
        AgentRow {
            id: id.into(),
            name: id.into(),
            icon: None,
            tint: None,
            device_id: "dev".into(),
            space_ids: Vec::new(),
            chat_id: format!("chat-{id}"),
            coordinator: config(),
            worker_defaults: None,
            autonomy: Autonomy::default(),
            limits: AgentLimits::default(),
            connectors: Vec::new(),
            state,
            open_questions: 0,
            home: None,
            order_key: None,
            previous_chat_ids: Vec::new(),
            created_at: at(created),
        }
    }

    fn task(id: &str, status: TaskStatus, attempts: Vec<Attempt>) -> Task {
        Task {
            id: id.into(),
            title: format!("Task {id}"),
            brief: String::new(),
            acceptance: String::new(),
            check: None,
            space_id: None,
            depends_on: Vec::new(),
            owned_paths: Vec::new(),
            status,
            attempts,
            notes: String::new(),
            pr_url: None,
            created_at: at(0),
            updated_at: at(0),
        }
    }

    fn attempt(chat: &str, ended: bool, check: Option<(bool, Option<i32>)>) -> Attempt {
        Attempt {
            chat_id: chat.into(),
            started_at: at(0),
            ended_at: ended.then(|| at(60)),
            outcome: None,
            check: check.map(|(passed, exit_code)| CheckResult {
                command: "cargo test".into(),
                cwd: "/w".into(),
                exit_code,
                passed,
                tail: String::new(),
                ran_at: at(60),
                duration_ms: 10,
            }),
        }
    }

    /// "Needs you" is the open prompt and nothing else: it goes when the
    /// host closes the prompt, and no amount of work in any state brings it
    /// back.
    #[test]
    fn agents_need_you_only_while_a_prompt_is_open() {
        use ChatIndicator as C;
        for coordinator in [C::Idle, C::Working, C::Completed, C::Errored] {
            for state in [AgentState::Active, AgentState::Paused] {
                assert_eq!(
                    agent_status(state, coordinator, 3, 1),
                    AgentStatus::NeedsYou,
                    "{coordinator:?} {state:?}"
                );
                assert_ne!(
                    agent_status(state, coordinator, 3, 0),
                    AgentStatus::NeedsYou,
                    "{coordinator:?} {state:?}: closed, so it no longer needs you"
                );
            }
        }
    }

    #[test]
    fn a_question_outranks_work_and_pause_shows_only_when_quiet() {
        use ChatIndicator as C;
        assert_eq!(
            agent_status(AgentState::Active, C::Working, 2, 1),
            AgentStatus::NeedsYou
        );
        assert_eq!(
            agent_status(AgentState::Active, C::AwaitingInput, 0, 0),
            AgentStatus::NeedsYou
        );
        assert_eq!(
            agent_status(AgentState::Active, C::Idle, 2, 0),
            AgentStatus::Working { workers: 2 }
        );
        assert_eq!(
            agent_status(AgentState::Paused, C::Working, 0, 0),
            AgentStatus::Working { workers: 0 }
        );
        assert_eq!(
            agent_status(AgentState::Paused, C::Idle, 0, 0),
            AgentStatus::Paused
        );
        assert_eq!(
            agent_status(AgentState::Active, C::Errored, 0, 0),
            AgentStatus::Errored
        );
        assert_eq!(
            agent_status(AgentState::Active, C::Completed, 0, 0),
            AgentStatus::Unread
        );
        assert_eq!(
            agent_status(AgentState::Paused, C::Completed, 0, 0),
            AgentStatus::Unread
        );
        assert_eq!(
            agent_status(AgentState::Active, C::Completed, 1, 0),
            AgentStatus::Working { workers: 1 }
        );
        assert_eq!(AgentStatus::Unread.label(), "New reply");
        assert_eq!(AgentStatus::Working { workers: 0 }.label(), "Working");
        assert_eq!(
            AgentStatus::Working { workers: 1 }.label(),
            "Working · 1 worker"
        );
        assert_eq!(
            AgentStatus::Working { workers: 3 }.label(),
            "Working · 3 workers"
        );
    }

    /// Archiving or restoring a coordinator chat from this device (the phone's
    /// local-first path, no host RPC) moves the Agent with it in the same
    /// registry write, so the Agents list follows at once. Other chats leave
    /// the Agents alone.
    #[test]
    fn archiving_a_coordinator_chat_archives_and_restores_its_agent() {
        use crate::demo::agents::{DOCS, DOCS_CHAT, RELEASE, RELEASE_CHAT, WORKER_FLAKY};
        use crate::{ClientConfig, Credentials};

        let dir = tempfile::tempdir().unwrap();
        let mut config = ClientConfig::new("https://edge.invalid", dir.path());
        config.device_id = "ios-test".into();
        let client = Client::new(
            config,
            Credentials::Demo(Default::default()),
            Arc::new(crate::events::NullListener),
        )
        .unwrap();
        let listed = |id: &str| client.workspace().agents.iter().any(|a| a.id == id);
        let state = |id: &str| client.agent(id).unwrap().state;
        let archived = |chat: &str| client.inner.workspace.chat(chat).unwrap().archived;
        assert!(listed(RELEASE) && listed(DOCS));

        client.archive_session(RELEASE_CHAT).unwrap();
        assert!(archived(RELEASE_CHAT));
        assert_eq!(state(RELEASE), AgentState::Archived);
        assert!(!listed(RELEASE), "an archived Agent leaves the list");

        client.unarchive_session(RELEASE_CHAT).unwrap();
        assert!(!archived(RELEASE_CHAT));
        assert_eq!(state(RELEASE), AgentState::Active);
        assert!(listed(RELEASE), "restored in the same write as its chat");

        // A Paused Agent archives with its chat and comes back Active.
        assert_eq!(state(DOCS), AgentState::Paused);
        client.archive_session(DOCS_CHAT).unwrap();
        assert_eq!(state(DOCS), AgentState::Archived);
        client.unarchive_session(DOCS_CHAT).unwrap();
        assert_eq!(state(DOCS), AgentState::Active);

        // A worker (not a coordinator) is just a chat.
        client.archive_session(WORKER_FLAKY).unwrap();
        assert!(archived(WORKER_FLAKY));
        assert_eq!(state(RELEASE), AgentState::Active);
        assert!(listed(RELEASE) && listed(DOCS));
    }

    /// An Agent and its coordinator chat share one name. Renaming the chat
    /// from this device (the phone's local-first path, no host RPC) renames
    /// the Agent in the same registry write, so the Agents list follows at
    /// once; renaming the Agent through its host retitles the chat. A name
    /// an Agent may not have is refused before anything is written. Other
    /// chats are just chats.
    #[tokio::test]
    async fn renaming_a_coordinator_chat_renames_its_agent_and_back() {
        use crate::demo::agents::{RELEASE, RELEASE_CHAT, WORKER_FLAKY};
        use crate::{ClientConfig, Credentials};

        let dir = tempfile::tempdir().unwrap();
        let mut config = ClientConfig::new("https://edge.invalid", dir.path());
        config.device_id = "ios-test".into();
        let client = Client::new(
            config,
            Credentials::Demo(Default::default()),
            Arc::new(crate::events::NullListener),
        )
        .unwrap();
        let title = |chat: &str| client.inner.workspace.chat(chat).unwrap().title.clone();
        let names = || {
            let listed = client.workspace().agent_for_chat(RELEASE_CHAT).unwrap().name.clone();
            (client.agent(RELEASE).unwrap().name, listed, title(RELEASE_CHAT))
        };
        let all = |name: &str| (name.to_owned(), name.to_owned(), Some(name.to_owned()));

        client.rename_session(RELEASE_CHAT, "  Ship It ").unwrap();
        assert_eq!(names(), all("Ship It"));

        let patch = AgentPatch {
            name: Some("Ops".into()),
            ..Default::default()
        };
        let row = client.update_agent(RELEASE, &patch).await.unwrap();
        assert_eq!(row.name, "Ops");
        assert_eq!(names(), all("Ops"));

        for bad in ["  ".to_owned(), "x".repeat(MAX_AGENT_NAME_CHARS + 1)] {
            let err = client.rename_session(RELEASE_CHAT, &bad).unwrap_err();
            assert!(matches!(err, ClientError::InvalidArgument(_)), "{err:?}");
            assert_eq!(names(), all("Ops"));
        }

        // A worker (not a coordinator) is just a chat, with a chat's rules.
        let long = "x".repeat(MAX_AGENT_NAME_CHARS + 1);
        client.rename_session(WORKER_FLAKY, &long).unwrap();
        assert_eq!(title(WORKER_FLAKY), Some(long));
        assert_eq!(names(), all("Ops"));
    }

    #[test]
    fn only_live_agents_claim_their_coordinator_chats() {
        let agents = [
            agent("a", 0, AgentState::Active),
            agent("p", 1, AgentState::Paused),
            agent("gone", 2, AgentState::Archived),
        ];
        let ids = coordinator_chat_ids(&agents);
        assert!(ids.contains("chat-a") && ids.contains("chat-p"));
        assert!(!ids.contains("chat-gone"));
    }

    #[test]
    fn the_board_groups_by_column_and_reads_attempts_checks_and_workers() {
        let ledger = Ledger {
            tasks: vec![
                task(
                    "t-1",
                    TaskStatus::Done,
                    vec![attempt("w1", true, Some((true, Some(0))))],
                ),
                task(
                    "t-2",
                    TaskStatus::Running,
                    vec![
                        attempt("w2a", true, Some((false, Some(101)))),
                        attempt("w2b", false, None),
                    ],
                ),
                task("t-3", TaskStatus::Pending, Vec::new()),
                task("t-4", TaskStatus::Review, vec![attempt("w4", true, None)]),
                task("t-5", TaskStatus::Verifying, Vec::new()),
            ],
            next_id: 6,
        };
        let groups = board(&ledger, 3, |_| None);
        let shape: Vec<(BoardColumn, Vec<&str>)> = groups
            .iter()
            .map(|g| (g.column, g.tasks.iter().map(|t| t.id.as_str()).collect()))
            .collect();
        assert_eq!(
            shape,
            [
                (BoardColumn::Running, vec!["t-2"]),
                (BoardColumn::Checking, vec!["t-4", "t-5"]),
                (BoardColumn::Pending, vec!["t-3"]),
                (BoardColumn::Done, vec!["t-1"]),
            ]
        );
        let running = &groups[0].tasks[0];
        assert_eq!(running.attempt_label.as_deref(), Some("Attempt 2 of 3"));
        assert_eq!(
            running.check,
            Some((false, "Check failed (exit 101)".into())),
            "the newest check that ran, even from an earlier attempt"
        );
        assert_eq!(running.worker_chat_id.as_deref(), Some("w2b"));
        assert!(running.worker_live);
        let review = &groups[1].tasks[0];
        assert_eq!(review.worker_chat_id.as_deref(), Some("w4"));
        assert!(!review.worker_live, "the last worker, finished");
        assert_eq!(groups[2].tasks[0].attempt_label, None);
        assert_eq!(
            groups[3].tasks[0].check,
            Some((true, "Check passed".into()))
        );
        assert_eq!(groups[1].label, "Verifying / Review");
    }

    #[test]
    fn attempts_past_a_lowered_limit_still_read_sensibly() {
        let t = task(
            "t-1",
            TaskStatus::Blocked,
            vec![
                attempt("a", true, None),
                attempt("b", true, None),
                attempt("c", true, None),
            ],
        );
        assert_eq!(attempt_label(&t, 2).as_deref(), Some("Attempt 3 of 3"));
    }

    #[test]
    fn create_params_trim_and_drop_an_empty_directive() {
        let params = create_agent_params(
            "  Release train ",
            &["space-1".into()],
            &config(),
            Autonomy::Cautious,
            "  ",
        )
        .unwrap();
        assert_eq!(params["name"], "Release train");
        assert_eq!(params["autonomy"], "cautious");
        assert_eq!(params["coordinator"]["sandbox"], "workspace-write");
        assert!(params.get("directive").is_none());
        assert!(create_agent_params(" ", &[], &config(), Autonomy::Pragmatic, "").is_err());
    }

    #[test]
    fn the_look_rides_on_the_create_params() {
        let mut params =
            create_agent_params("Ops", &[], &config(), Autonomy::Pragmatic, "").unwrap();
        set_agent_look(&mut params, Some(" rocket "), Some("")).unwrap();
        assert_eq!(params["icon"], "rocket");
        assert!(params.get("tint").is_none());
        set_agent_look(&mut params, None, Some("teal")).unwrap();
        assert_eq!(
            (params["icon"].as_str(), params["tint"].as_str()),
            (Some("rocket"), Some("teal"))
        );
        assert!(set_agent_look(&mut params, None, Some("#00ff00")).is_err());
    }

    #[test]
    fn reorder_agents_updates_workspace_and_converges_across_replicas() {
        use crate::demo::agents::{DOCS, RELEASE, TRIAGE};
        use crate::{ClientConfig, Credentials};

        let make_client = |device_id: &str| {
            let dir = tempfile::tempdir().unwrap();
            let mut config = ClientConfig::new("https://edge.invalid", dir.path());
            config.device_id = device_id.into();
            let client = Client::new(
                config,
                Credentials::Dev {
                    user_id: "u1".into(),
                    org_id: "org1".into(),
                },
                Arc::new(crate::events::NullListener),
            )
            .unwrap();
            (dir, client)
        };

        let (_dir_ios, ios) = make_client("ios-phone");
        let (_dir_mac, mac) = make_client("mac-desktop");

        let mut server: std::collections::HashMap<(String, String), zeron_doc::RegistryRow> =
            std::collections::HashMap::new();
        let mut seq = 0u64;
        let mut sync_pair = |from: &Client, to: &Client| {
            let batches = from.inner.workspace.mutate(|doc| doc.take_pushable());
            let mut changed = Vec::new();
            for batch in batches {
                for op in &batch.ops {
                    let key = (op.kind.clone(), op.id.clone());
                    let (next, did) = zeron_doc::apply_op(server.get(&key), op);
                    if let Some(row) = next {
                        server.insert(key, row.clone());
                        if did {
                            changed.push(row);
                        }
                    }
                }
                from.inner
                    .workspace
                    .mutate(|doc| doc.ack_batch(&batch.batch, seq + 1));
            }
            if !changed.is_empty() {
                seq += 1;
                let s = seq;
                for client in [from, to] {
                    let rows = changed.clone();
                    client.inner.workspace.mutate(|doc| {
                        let _ = doc.apply_rows(s, rows);
                    });
                    client.inner.recompute_workspace();
                }
            }
        };

        // Seed three Agents on mac and sync them to ios.
        let now = chrono::Utc::now().timestamp_millis();
        mac.inner
            .registry_write(|doc| {
                for agent in crate::demo::agents::rows(now) {
                    doc.upsert_agent(&agent)?;
                }
                Ok(())
            })
            .unwrap();
        sync_pair(&mac, &ios);

        let ids = |c: &Client| -> Vec<String> {
            c.workspace().agents.iter().map(|a| a.id.clone()).collect()
        };
        assert_eq!(ids(&ios), vec![RELEASE, TRIAGE, DOCS]);
        assert_eq!(ids(&mac), vec![RELEASE, TRIAGE, DOCS]);

        // Reorder on iOS: updates local workspace immediately, then converges on Mac.
        ios.reorder_agents(&[DOCS.into(), RELEASE.into(), TRIAGE.into()])
            .unwrap();
        assert_eq!(ids(&ios), vec![DOCS, RELEASE, TRIAGE]);

        sync_pair(&ios, &mac);
        assert_eq!(ids(&mac), vec![DOCS, RELEASE, TRIAGE]);
        assert_eq!(ids(&ios), vec![DOCS, RELEASE, TRIAGE]);
    }
}
