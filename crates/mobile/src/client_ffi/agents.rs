//! Agents (`zc::agents`): the registry's Agent rows with their derived
//! status for the session list, and the host-owned Agent RPCs (ledger, Needs
//! you, memory, settings) the Agent screen drives on the Agent's host.

use std::sync::Arc;

use zeron_client as zc;
use zeron_proto::agents::{AgentLimits, AgentPatch, AgentState, Autonomy, look};

use super::host_bridge::HostWatch;
use super::{ChatConfig, ChatIndicator, CoreClient, CoreError, CoreResult, on_runtime};

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum AgentStatusKind {
    NeedsYou,
    Working,
    Errored,
    /// The coordinator finished a turn nobody has seen yet.
    Unread,
    Paused,
    Idle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum AgentLifecycle {
    Active,
    Paused,
    Archived,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum AgentAutonomy {
    /// Asks before starting each task and before any outward action.
    Cautious,
    /// Starts and steers its own workers; asks before merging or posting.
    Pragmatic,
    /// Also marks PRs ready and posts updates; still asks to merge.
    Autonomous,
}

/// One Agent, as the session list draws it.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct AgentRowView {
    pub id: String,
    pub name: String,
    /// The stored icon and tint, for pickers; draw with `glyph`/`tint_rgb`.
    pub icon: Option<String>,
    pub tint: Option<String>,
    pub glyph: AgentGlyph,
    /// `0xRRGGBB`; `None` draws the neutral tile.
    pub tint_rgb: Option<u32>,
    /// The host device (coordinator, home folder and ledger live there).
    pub device_id: String,
    pub device_name: Option<String>,
    pub device_online: bool,
    /// The coordinator chat: opens in the ordinary session screen.
    pub chat_id: String,
    pub space_ids: Vec<String>,
    pub project_names: Vec<String>,
    pub state: AgentLifecycle,
    pub autonomy: AgentAutonomy,
    /// Workers at once.
    pub width: u32,
    pub attempts_per_task: u32,
    /// Decisions waiting on the user in the coordinator's chat (published
    /// by the host; at most one).
    pub open_questions: u32,
    pub status: AgentStatusKind,
    /// "Needs you", "Working · 2 workers", "New reply", "Paused", "Idle".
    pub status_label: String,
    pub working_workers: u32,
    /// Worker chats not archived.
    pub worker_count: u32,
    pub harness: Option<String>,
    pub model_label: Option<String>,
    pub home: Option<String>,
    pub last_activity_ms: i64,
    pub time_label: String,
    pub unseen: bool,
}

impl From<&zc::agents::AgentView> for AgentRowView {
    fn from(a: &zc::agents::AgentView) -> Self {
        Self {
            id: a.id.clone(),
            name: a.name.clone(),
            icon: a.icon.clone(),
            tint: a.tint.clone(),
            glyph: look::glyph(a.icon.as_deref(), &a.name).into(),
            tint_rgb: look::tint(a.tint.as_deref()).map(|t| t.rgb),
            device_id: a.device_id.clone(),
            device_name: a.device_name.clone(),
            device_online: a.device_online,
            chat_id: a.chat_id.clone(),
            space_ids: a.space_ids.clone(),
            project_names: a.project_names.clone(),
            state: a.row.state.into(),
            autonomy: a.row.autonomy.into(),
            width: a.row.limits.width,
            attempts_per_task: a.row.limits.attempts_per_task,
            open_questions: a.row.open_questions,
            status: match a.status {
                zc::agents::AgentStatus::NeedsYou => AgentStatusKind::NeedsYou,
                zc::agents::AgentStatus::Working { .. } => AgentStatusKind::Working,
                zc::agents::AgentStatus::Errored => AgentStatusKind::Errored,
                zc::agents::AgentStatus::Unread => AgentStatusKind::Unread,
                zc::agents::AgentStatus::Paused => AgentStatusKind::Paused,
                zc::agents::AgentStatus::Idle => AgentStatusKind::Idle,
            },
            status_label: a.status_label(),
            working_workers: a.working_workers,
            worker_count: a.workers.len() as u32,
            harness: a.harness.clone(),
            model_label: a.model_label.clone(),
            home: a.row.home.clone(),
            last_activity_ms: a.last_activity_ms,
            time_label: a.time_label.clone(),
            unseen: a.unseen,
        }
    }
}

impl From<AgentState> for AgentLifecycle {
    fn from(s: AgentState) -> Self {
        match s {
            AgentState::Active => Self::Active,
            AgentState::Paused => Self::Paused,
            AgentState::Archived => Self::Archived,
        }
    }
}

impl From<AgentLifecycle> for AgentState {
    fn from(s: AgentLifecycle) -> Self {
        match s {
            AgentLifecycle::Active => Self::Active,
            AgentLifecycle::Paused => Self::Paused,
            AgentLifecycle::Archived => Self::Archived,
        }
    }
}

impl From<Autonomy> for AgentAutonomy {
    fn from(a: Autonomy) -> Self {
        match a {
            Autonomy::Cautious => Self::Cautious,
            Autonomy::Pragmatic => Self::Pragmatic,
            Autonomy::Autonomous => Self::Autonomous,
        }
    }
}

impl From<AgentAutonomy> for Autonomy {
    fn from(a: AgentAutonomy) -> Self {
        match a {
            AgentAutonomy::Cautious => Self::Cautious,
            AgentAutonomy::Pragmatic => Self::Pragmatic,
            AgentAutonomy::Autonomous => Self::Autonomous,
        }
    }
}

/// What an Agent's tile shows.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum AgentGlyph {
    /// An icon bundled as the `agent-<name>` image.
    Icon { name: String },
    /// Free text (an emoji), drawn as is.
    Text { text: String },
    /// The Agent's initial.
    Initial { letter: String },
}

impl From<look::Glyph> for AgentGlyph {
    fn from(glyph: look::Glyph) -> Self {
        match glyph {
            look::Glyph::Icon(name) => Self::Icon {
                name: name.to_owned(),
            },
            look::Glyph::Text(text) => Self::Text { text },
            look::Glyph::Initial(letter) => Self::Initial { letter },
        }
    }
}

/// A tile colour the pickers offer.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct AgentTintChoice {
    pub key: String,
    pub label: String,
    /// `0xRRGGBB`.
    pub rgb: u32,
}

/// The icons the pickers offer, in order (bundled as `agent-<name>`).
#[uniffi::export]
pub fn agent_icon_names() -> Vec<String> {
    look::ICONS.iter().map(|name| (*name).to_owned()).collect()
}

/// The tile colours the pickers offer, in order.
#[uniffi::export]
pub fn agent_tint_choices() -> Vec<AgentTintChoice> {
    look::TINTS
        .iter()
        .map(|tint| AgentTintChoice {
            key: tint.key.to_owned(),
            label: tint.label.to_owned(),
            rgb: tint.rgb,
        })
        .collect()
}

/// The autonomy's name and what it allows, for pickers.
#[uniffi::export]
pub fn agent_autonomy_label(autonomy: AgentAutonomy) -> String {
    Autonomy::from(autonomy).label().to_owned()
}

/// One task on the Board.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct AgentTaskView {
    /// `t-3`.
    pub id: String,
    pub title: String,
    /// "Running", "Review", …
    pub status_label: String,
    /// "Attempt 2 of 3", once a worker started on it.
    pub attempt_label: Option<String>,
    /// The latest acceptance check: passed, and its line.
    pub check_passed: Option<bool>,
    pub check_label: Option<String>,
    /// The live worker's chat, else the last worker's.
    pub worker_chat_id: Option<String>,
    pub worker_live: bool,
    pub worker_title: Option<String>,
    pub worker_indicator: Option<ChatIndicator>,
    pub notes: String,
    pub pr_url: Option<String>,
}

/// A Board group: Running, Verifying / Review, Pending, Blocked, Done,
/// Cancelled (empty ones left out).
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct AgentBoardGroup {
    /// `running`, `checking`, `pending`, `blocked`, `done`, `cancelled`.
    pub id: String,
    pub label: String,
    pub tasks: Vec<AgentTaskView>,
}

/// What the Agent screen shows from the host.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct AgentDetailView {
    pub board: Vec<AgentBoardGroup>,
    pub memory_files: Vec<String>,
}

fn column_id(column: zc::agents::BoardColumn) -> &'static str {
    use zc::agents::BoardColumn as C;
    match column {
        C::Running => "running",
        C::Checking => "checking",
        C::Pending => "pending",
        C::Blocked => "blocked",
        C::Done => "done",
        C::Cancelled => "cancelled",
    }
}

impl From<zc::agents::AgentDetailView> for AgentDetailView {
    fn from(d: zc::agents::AgentDetailView) -> Self {
        Self {
            board: d
                .board
                .into_iter()
                .map(|group| AgentBoardGroup {
                    id: column_id(group.column).to_owned(),
                    label: group.label,
                    tasks: group
                        .tasks
                        .into_iter()
                        .map(|t| AgentTaskView {
                            id: t.id,
                            title: t.title,
                            status_label: t.status.label().to_owned(),
                            attempt_label: t.attempt_label,
                            check_passed: t.check.as_ref().map(|(passed, _)| *passed),
                            check_label: t.check.map(|(_, label)| label),
                            worker_chat_id: t.worker_chat_id,
                            worker_live: t.worker_live,
                            worker_title: t.worker.as_ref().map(|w| w.title.clone()),
                            worker_indicator: t.worker.as_ref().map(|w| w.indicator.into()),
                            notes: t.notes,
                            pr_url: t.pr_url,
                        })
                        .collect(),
                })
                .collect(),
            memory_files: d.memory_files,
        }
    }
}

/// Settings to change; `None` leaves one as it is.
#[derive(Debug, Clone, Default, PartialEq, uniffi::Record)]
pub struct AgentSettingsPatch {
    #[uniffi(default = None)]
    pub name: Option<String>,
    #[uniffi(default = None)]
    pub state: Option<AgentLifecycle>,
    #[uniffi(default = None)]
    pub autonomy: Option<AgentAutonomy>,
    #[uniffi(default = None)]
    pub width: Option<u32>,
    #[uniffi(default = None)]
    pub attempts_per_task: Option<u32>,
    /// An icon name or text; `""` clears it.
    #[uniffi(default = None)]
    pub icon: Option<String>,
    /// A tint key; `""` clears it.
    #[uniffi(default = None)]
    pub tint: Option<String>,
}

/// The registry patch for `p`; limits are written whole, so the ones not
/// being changed keep `current`'s values.
fn agent_patch(p: AgentSettingsPatch, current: AgentLimits) -> AgentPatch {
    let limits = (p.width.is_some() || p.attempts_per_task.is_some()).then(|| AgentLimits {
        width: p.width.unwrap_or(current.width),
        attempts_per_task: p.attempts_per_task.unwrap_or(current.attempts_per_task),
    });
    let cleared = |value: Option<String>| {
        value.map(|value| Some(value.trim().to_owned()).filter(|value| !value.is_empty()))
    };
    AgentPatch {
        icon: cleared(p.icon),
        tint: cleared(p.tint),
        name: p.name,
        state: p.state.map(Into::into),
        autonomy: p.autonomy.map(Into::into),
        limits,
        ..AgentPatch::default()
    }
}

/// A new Agent: its id and its coordinator chat.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct CreatedAgent {
    pub agent_id: String,
    pub chat_id: String,
}

/// `WatchAgentDetail` frames, on a client thread.
#[uniffi::export(with_foreign)]
pub trait AgentDetailSink: Send + Sync {
    fn on_detail(&self, detail: AgentDetailView);
    /// The stream ended (link dropped, host restarted). Never called after
    /// `HostWatch.cancel()`.
    fn on_end(&self);
}

#[uniffi::export]
impl CoreClient {
    /// Non-archived Agents, in synced order (oldest first before any reorder).
    pub fn agents(&self) -> Vec<AgentRowView> {
        self.client
            .workspace()
            .agents
            .iter()
            .map(|a| AgentRowView::from(&**a))
            .collect()
    }

    /// Reorder non-archived Agents locally and sync via the registry CRDT.
    pub fn reorder_agents(&self, agent_ids: Vec<String>) -> CoreResult<()> {
        Ok(self.client.reorder_agents(&agent_ids)?)
    }

    /// The listed Agent whose coordinator is `chat_id`.
    pub fn agent_for_chat(&self, chat_id: String) -> Option<AgentRowView> {
        self.client
            .workspace()
            .agent_for_chat(&chat_id)
            .map(|a| AgentRowView::from(&**a))
    }

    /// Everything the Agent screen shows, from the Agent's host.
    pub async fn agent_detail(&self, agent_id: String) -> CoreResult<AgentDetailView> {
        let client = self.client.clone();
        on_runtime(async move {
            let detail = client.agent_detail(&agent_id).await?;
            Ok(client.agent_detail_view(&agent_id, &detail).into())
        })
        .await
    }

    /// Follow the Agent's detail on its host: a frame per change.
    pub async fn watch_agent_detail(
        &self,
        agent_id: String,
        sink: Arc<dyn AgentDetailSink>,
    ) -> CoreResult<Arc<HostWatch>> {
        let client = self.client.clone();
        let watch = on_runtime(async move {
            let ended = sink.clone();
            let viewer = client.clone();
            let id = agent_id.clone();
            client
                .watch_agent_detail(
                    &agent_id,
                    move |detail| sink.on_detail(viewer.agent_detail_view(&id, &detail).into()),
                    move || ended.on_end(),
                )
                .await
        })
        .await?;
        Ok(Arc::new(HostWatch(watch)))
    }

    /// Answer the open decision in the coordinator's chat (an option, or
    /// typed text); it reaches the coordinator as the user's message.
    pub async fn answer_agent(
        &self,
        agent_id: String,
        item_id: String,
        answer: String,
    ) -> CoreResult<()> {
        let client = self.client.clone();
        on_runtime(async move { client.answer_agent(&agent_id, &item_id, &answer).await }).await
    }

    pub async fn agent_directive(&self, agent_id: String, text: String) -> CoreResult<()> {
        let client = self.client.clone();
        on_runtime(async move { client.agent_directive(&agent_id, &text).await }).await
    }

    /// A memory file's markdown.
    pub async fn read_agent_memory(&self, agent_id: String, path: String) -> CoreResult<String> {
        let client = self.client.clone();
        on_runtime(async move { client.read_agent_memory(&agent_id, &path).await }).await
    }

    pub async fn update_agent(
        &self,
        agent_id: String,
        patch: AgentSettingsPatch,
    ) -> CoreResult<()> {
        let current = self
            .client
            .agent(&agent_id)
            .ok_or_else(|| CoreError::NotFound {
                message: format!("agent {agent_id}"),
            })?
            .limits;
        let patch = agent_patch(patch, current);
        let client = self.client.clone();
        on_runtime(async move { client.update_agent(&agent_id, &patch).await.map(|_| ()) }).await
    }

    /// Create an Agent on `device_id` (every project must live there).
    pub async fn create_agent(
        &self,
        device_id: String,
        name: String,
        space_ids: Vec<String>,
        coordinator: ChatConfig,
        autonomy: AgentAutonomy,
        directive: String,
        icon: Option<String>,
        tint: Option<String>,
    ) -> CoreResult<CreatedAgent> {
        let coordinator: zc::ChatConfig = coordinator.try_into()?;
        let mut params = zc::agents::create_agent_params(
            &name,
            &space_ids,
            &coordinator,
            autonomy.into(),
            &directive,
        )?;
        zc::agents::set_agent_look(&mut params, icon.as_deref(), tint.as_deref())?;
        let client = self.client.clone();
        on_runtime(async move {
            client
                .create_agent(&device_id, params)
                .await
                .map(|row| CreatedAgent {
                    agent_id: row.id,
                    chat_id: row.chat_id,
                })
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_one_limit_keeps_the_other() {
        let current = AgentLimits {
            width: 6,
            attempts_per_task: 2,
        };
        let patch = agent_patch(
            AgentSettingsPatch {
                width: Some(3),
                ..Default::default()
            },
            current,
        );
        assert_eq!(
            patch.limits,
            Some(AgentLimits {
                width: 3,
                attempts_per_task: 2
            })
        );
        let pause = agent_patch(
            AgentSettingsPatch {
                state: Some(AgentLifecycle::Paused),
                ..Default::default()
            },
            current,
        );
        assert_eq!(pause.limits, None, "untouched limits are not written");
        assert_eq!(pause.state, Some(AgentState::Paused));
        assert_eq!(
            serde_json::to_value(&pause).unwrap(),
            serde_json::json!({ "state": "paused" })
        );
    }

    #[test]
    fn an_empty_icon_or_tint_clears_it() {
        let current = AgentLimits::default();
        let patch = agent_patch(
            AgentSettingsPatch {
                icon: Some("rocket".into()),
                tint: Some(String::new()),
                ..Default::default()
            },
            current,
        );
        assert_eq!(
            serde_json::to_value(&patch).unwrap(),
            serde_json::json!({ "icon": "rocket", "tint": null })
        );
        assert_eq!(agent_icon_names().len(), look::ICONS.len());
        assert!(agent_tint_choices().iter().any(|t| t.key == "teal"));
    }
}
