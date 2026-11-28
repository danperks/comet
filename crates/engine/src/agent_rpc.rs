//! Engine side of Zeron's own agent tools: the hubs they act through and the
//! RPC methods `zeron mcp` calls.
//!
//! `EngineRpc::handle` routes every method [`handles`] claims here (after its
//! relay-forwarding check, which consults [`forwardable`]). The hubs are
//! created once per engine core ([`AgentHubs::load`]) and cloned into every
//! `EngineRpc` it builds, so the IPC server, relay host and in-process UI
//! client all share them.

use futures::StreamExt;
use futures::stream::BoxStream;
use serde::Deserialize;
use tokio::sync::watch;
use zeron_proto::agent_tools::AgentToolPolicyPatch;
use zeron_proto::open_url::OpenUrlTarget;
use zeron_rpc::{RpcError, RpcReply, methods, parse_params};

use crate::EngineRpc;
use crate::doc_host::DocHost;
use crate::sessions::SessionsEngine;
use crate::workspace_host::WorkspaceHost;

mod agent_scope;
mod agents_rpc;
mod computer;
mod notify_user;
mod open_url;
mod policy;
mod search_chats;
mod secure_input;
pub(crate) mod sleep;

pub(crate) use agent_scope::agent_scope;
pub use computer::ComputerHub;
pub use notify_user::NotifyUserHub;
pub use open_url::OpenUrlHub;
pub use policy::{AgentToolStore, policy_for};
pub use secure_input::SecureInputHub;
pub use sleep::SleepScheduler;

/// Shared state behind the agent tools. Cheap to clone.
#[derive(Clone, Default)]
pub struct AgentHubs {
    pub open_url: OpenUrlHub,
    pub notify_user: NotifyUserHub,
    pub secure_input: SecureInputHub,
    pub tools: AgentToolStore,
    pub computer: ComputerHub,
    device_id: String,
    workspace: Option<WorkspaceHost>,
    docs: Option<DocHost>,
    runs: Option<SessionsEngine>,
    sleeps: Option<SleepScheduler>,
    agents: Option<crate::agents::AgentHost>,
}

impl AgentHubs {
    /// Open this device's stores and make its policy visible to
    /// `agent_mcp::injects`.
    pub fn load(data_dir: &std::path::Path, device_id: &str) -> Self {
        let tools = AgentToolStore::load(data_dir);
        policy::register(device_id, &tools);
        Self {
            open_url: OpenUrlHub::new(),
            notify_user: NotifyUserHub::new(),
            secure_input: SecureInputHub::default(),
            tools,
            computer: ComputerHub::load(data_dir),
            device_id: device_id.to_owned(),
            workspace: None,
            docs: None,
            runs: None,
            sleeps: None,
            agents: None,
        }
    }

    /// The registry, for relaying pings to the user's other devices.
    pub fn with_workspace(mut self, workspace: &WorkspaceHost) -> Self {
        self.workspace = Some(workspace.clone());
        self
    }

    /// Chat transcripts, for searching the chats this device hosts.
    pub fn with_docs(mut self, docs: &DocHost) -> Self {
        self.docs = Some(docs.clone());
        self
    }

    /// Live runs, for tools that act on a chat's running turn.
    pub fn with_runs(mut self, sessions: &SessionsEngine) -> Self {
        self.runs = Some(sessions.clone());
        self
    }

    /// Agent sleeps and pushed replies, kept in `store_root` (identity-scoped,
    /// beside the docs) and woken through `docs`' command ledger. Waits on
    /// other chats follow the merged session rows, so call this after
    /// [`Self::with_workspace`] and [`Self::with_runs`].
    pub fn with_sleeps(
        mut self,
        store_root: &std::path::Path,
        docs: &DocHost,
    ) -> Result<Self, crate::EngineError> {
        let rows = match (&self.workspace, &self.runs) {
            (Some(workspace), Some(sessions)) => {
                let workspace = workspace.clone();
                let sessions = sessions.clone();
                Some(
                    Box::new(move || workspace.merged_sessions_watch(sessions.watch_sessions()))
                        as sleep::RowsSource,
                )
            }
            _ => None,
        };
        self.sleeps = Some(SleepScheduler::attach(store_root, docs, rows)?);
        Ok(self)
    }

    /// Agents hosted here, kept in `store_root/agents`. Call after
    /// [`Self::with_workspace`], [`Self::with_docs`] and [`Self::with_runs`].
    pub fn with_agents(mut self, store_root: &std::path::Path) -> Self {
        if let (Some(workspace), Some(docs), Some(sessions)) =
            (&self.workspace, &self.docs, &self.runs)
        {
            self.agents = Some(crate::agents::AgentHost::attach(
                store_root, workspace, docs, sessions,
            ));
        }
        self
    }

    pub fn agents(&self) -> Result<&crate::agents::AgentHost, RpcError> {
        self.agents
            .as_ref()
            .ok_or_else(|| RpcError::Failed("agents are not wired on this engine".into()))
    }

    fn sleeps(&self) -> Result<&SleepScheduler, RpcError> {
        self.sleeps
            .as_ref()
            .ok_or_else(|| RpcError::Failed("agent tools are not wired to sleeps".into()))
    }

    fn runs(&self) -> Result<&SessionsEngine, RpcError> {
        self.runs
            .as_ref()
            .ok_or_else(|| RpcError::Failed("agent tools are not wired to live runs".into()))
    }

    fn docs(&self) -> Result<&DocHost, RpcError> {
        self.docs
            .as_ref()
            .ok_or_else(|| RpcError::Failed("agent tools are not wired to chat docs".into()))
    }

    fn workspace(&self) -> Result<&WorkspaceHost, RpcError> {
        self.workspace
            .as_ref()
            .ok_or_else(|| RpcError::Failed("agent tools are not wired to the registry".into()))
    }
}

impl EngineRpc {
    /// Share `hubs` with this service (the engine core's, not a fresh set).
    pub fn with_agent_hubs(mut self, hubs: AgentHubs) -> Self {
        self.agent_hubs = hubs;
        self
    }
}

pub fn handles(method: &str) -> bool {
    matches!(
        method,
        methods::OPEN_URL
            | methods::WATCH_OPEN_URL
            | methods::NOTIFY_USER
            | methods::WATCH_NOTIFY_USER
            | methods::WATCH_AGENT_NOTIFY
            | methods::SEARCH_CHATS
            | methods::SLEEP
            | methods::EXPECT_REPLY
            | methods::WAKE_NOW
            | methods::LIST_SLEEPS
            | methods::WATCH_SLEEPS
            | methods::SECURE_INPUT
            | methods::SUBMIT_SECURE_INPUT
            | methods::WATCH_SECURE_INPUT
            | methods::SET_CHAT_WORKSPACE
            | methods::GET_AGENT_TOOL_POLICY
            | methods::SET_AGENT_TOOL_POLICY
            | methods::MCP_CONNECTED
    ) || agents_rpc::handles(method)
        || computer::handles(method)
}

/// Methods that honour `targetDeviceId` (answered by the addressed device):
/// the policy is per device, and Settings may edit another device's; a chat
/// search scans the transcripts the addressed device hosts; a chat's sleep
/// timer (and the replies pushed to it) is held by its host, which is also
/// where the woken turn runs; a secure-input request waits on (and a secret
/// goes straight to) the host; a chat moves between its host's own projects;
/// an Agent's home folder and ledger live on its host, and a worker's
/// acceptance check runs on the device that hosts the worker chat
/// (`AgentRunCheck`).
pub fn forwardable(method: &str) -> bool {
    matches!(
        method,
        methods::GET_AGENT_TOOL_POLICY
            | methods::SET_AGENT_TOOL_POLICY
            | methods::SEARCH_CHATS
            | methods::SLEEP
            | methods::EXPECT_REPLY
            | methods::WAKE_NOW
            | methods::LIST_SLEEPS
            | methods::WATCH_SLEEPS
            | methods::SECURE_INPUT
            | methods::SUBMIT_SECURE_INPUT
            | methods::WATCH_SECURE_INPUT
            | methods::SET_CHAT_WORKSPACE
    ) || agents_rpc::forwardable(method)
}

/// Forwardable methods that stream (proxied by re-subscribing remotely).
pub fn is_stream(method: &str) -> bool {
    matches!(
        method,
        methods::WATCH_SLEEPS | methods::WATCH_SECURE_INPUT | methods::WATCH_AGENT_DETAIL
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenUrlParams {
    url: String,
    #[serde(default, alias = "where")]
    target: Option<String>,
    #[serde(default)]
    chat_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NotifyUserParams {
    title: String,
    #[serde(default, alias = "message")]
    body: Option<String>,
    #[serde(default)]
    urgency: Option<String>,
    #[serde(default, alias = "chatId")]
    session_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatParams {
    chat_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpConnectedParams {
    chat_id: String,
    run: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetChatWorkspaceParams {
    chat_id: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    space_id: Option<String>,
}

pub async fn handle(
    hubs: &AgentHubs,
    method: &str,
    params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    if computer::handles(method) {
        return computer::handle(hubs, method, params).await;
    }
    if agents_rpc::handles(method) {
        return agents_rpc::handle(hubs, method, params).await;
    }
    match method {
        methods::OPEN_URL => {
            let p: OpenUrlParams = parse_params(params)?;
            let target = match p.target.as_deref().map(str::trim) {
                None | Some("") => None,
                Some(raw) => Some(OpenUrlTarget::parse(raw).ok_or_else(|| {
                    RpcError::BadParams(format!(
                        "target must be \"internal\" or \"external\", got {raw:?}"
                    ))
                })?),
            };
            let chat_id = p.chat_id.filter(|id| !id.trim().is_empty());
            let event = hubs
                .open_url
                .request(&p.url, target, chat_id)
                .map_err(RpcError::BadParams)?;
            RpcReply::value(&event)
        }
        methods::WATCH_OPEN_URL => Ok(RpcReply::Stream(watch_stream(hubs.open_url.subscribe()))),
        methods::NOTIFY_USER => {
            let p: NotifyUserParams = parse_params(params)?;
            let body = p
                .body
                .ok_or_else(|| RpcError::BadParams("body is required".into()))?;
            let request = notify_user::NotifyRequest {
                title: &p.title,
                body: &body,
                urgency: p.urgency.as_deref(),
                session_id: p.session_id.as_deref(),
            };
            let (result, event) = hubs
                .notify_user
                .request(request, &hubs.device_id, crate::now_ms())
                .map_err(RpcError::BadParams)?;
            if let Some(event) = event
                && let Err(err) = hubs.workspace().and_then(|workspace| {
                    workspace
                        .set_agent_notify(&event)
                        .map_err(|e| RpcError::Failed(e.to_string()))
                })
            {
                tracing::debug!(error = %err, "agent notify registry relay skipped");
            }
            RpcReply::value(&result)
        }
        methods::WATCH_NOTIFY_USER => {
            Ok(RpcReply::Stream(watch_stream(hubs.notify_user.subscribe())))
        }
        methods::WATCH_AGENT_NOTIFY => {
            let frames = hubs
                .workspace()?
                .watch_agent_notify()
                .filter_map(|event| async move { serde_json::to_value(event).ok() });
            Ok(RpcReply::Stream(frames.boxed()))
        }
        methods::SEARCH_CHATS => {
            let request = parse_params(params)?;
            let result =
                search_chats::search_hosted_chats(hubs.workspace()?, hubs.docs()?, request)
                    .await
                    .map_err(RpcError::BadParams)?;
            RpcReply::value(&result)
        }
        methods::SLEEP => RpcReply::value(&sleep::sleep(hubs.sleeps()?, parse_params(params)?)?),
        methods::EXPECT_REPLY => {
            let mut params = params;
            if let Some(id) = params.get("chatId").and_then(|v| v.as_str()).map(ToOwned::to_owned)
                && let Some(next) = hubs.docs()?.redirect_coordinator(&id)
            {
                params["chatId"] = serde_json::json!(next);
            }
            RpcReply::value(&sleep::expect_reply(hubs.sleeps()?, parse_params(params)?)?)
        }
        methods::WAKE_NOW => {
            let p: ChatParams = parse_params(params)?;
            let woken = hubs
                .sleeps()?
                .wake_now(&p.chat_id)
                .map_err(|e| RpcError::Failed(e.to_string()))?;
            // Shaped like a cancellation, because that is what happens to the
            // timer; the wake itself arrives on the transcript.
            RpcReply::value(&zeron_proto::sleep::SleepResult {
                scheduled: None,
                replaced: woken,
                cancelled: true,
            })
        }
        methods::LIST_SLEEPS => {
            RpcReply::value(&serde_json::json!({ "sleeps": hubs.sleeps()?.pending() }))
        }
        methods::WATCH_SLEEPS => Ok(RpcReply::Stream(
            watch_stream(hubs.sleeps()?.subscribe())
                .map(|sleeps| serde_json::json!({ "sleeps": sleeps }))
                .boxed(),
        )),
        methods::SECURE_INPUT => {
            let sessions = hubs.runs()?;
            let workspace = hubs.workspace()?;
            let result =
                secure_input::request(&hubs.secure_input, workspace, sessions, params).await?;
            RpcReply::value(&result)
        }
        methods::SUBMIT_SECURE_INPUT => {
            let accepted = secure_input::submit(&hubs.secure_input, params)?;
            RpcReply::value(&serde_json::json!({ "accepted": accepted }))
        }
        methods::WATCH_SECURE_INPUT => Ok(RpcReply::Stream(watch_stream(
            hubs.secure_input.subscribe(),
        ))),
        methods::SET_CHAT_WORKSPACE => {
            let p: SetChatWorkspaceParams = parse_params(params)?;
            let sessions = hubs.runs()?;
            let result = hubs
                .workspace()?
                .set_chat_workspace(&p.chat_id, p.path.as_deref(), p.space_id.as_deref())
                .map_err(|e| RpcError::BadParams(e.to_string()))?;
            // Retarget only: interrupting would kill the turn that called
            // the tool. The next turn runs in the new folder.
            sessions.retarget_cwd(&p.chat_id, &result.cwd);
            RpcReply::value(&result)
        }
        methods::GET_AGENT_TOOL_POLICY => RpcReply::value(&hubs.tools.policy()),
        methods::MCP_CONNECTED => {
            let p: McpConnectedParams = parse_params(params)?;
            hubs.runs()?.note_mcp_connected(&p.chat_id, &p.run);
            RpcReply::value(&serde_json::json!({}))
        }
        methods::SET_AGENT_TOOL_POLICY => {
            let patch: AgentToolPolicyPatch = parse_params(params)?;
            let saved = hubs.tools.update(patch).map_err(RpcError::Failed)?;
            RpcReply::value(&saved)
        }
        other => Err(RpcError::UnknownMethod(other.to_owned())),
    }
}

/// Current value first, then every change.
fn watch_stream<T>(rx: watch::Receiver<T>) -> BoxStream<'static, serde_json::Value>
where
    T: serde::Serialize + Send + Sync + 'static,
{
    futures::stream::unfold((rx, false), |(mut rx, emitted)| async move {
        if emitted {
            rx.changed().await.ok()?;
        }
        let value = serde_json::to_value(&*rx.borrow_and_update()).ok()?;
        Some((value, (rx, true)))
    })
    .boxed()
}
