//! Zeron's own agent tools on top of the upstream catalog, and the gate that
//! decides what an agent may list and call.
//!
//! Upstream `tools.rs` calls in at four points: [`list`] (its catalog plus
//! ours, filtered), [`handles`] (ours are known tools), [`intercept`] (refuse
//! a gated tool by name, or dispatch one of ours), and `jsonrpc.rs` wraps
//! `instructions` and each `tools/call` result ([`instructions`],
//! [`lift_images`]). Everything else lives here, one file per tool.
//!
//! The [`Gate`] is decided at server start ([`init`]), or at a run's first
//! request when the engine serves the tools itself ([`init_served`]): a
//! server the engine
//! injected into a harness (upstream's `ZERON_CHAT_ID` origin) follows the
//! device's agent tool policy, read once from the engine; one a user runs by
//! hand is unfiltered, exactly upstream's behaviour. A policy group that is off is
//! hidden from `tools/list` and refused by name. Tools can also be locked
//! individually until something unlocks them (the computer-use tools, until
//! the user approves the chat): a locked tool stays listed and a call is
//! refused with the lock's reason. [`finish`] runs once stdin closes.

use std::collections::BTreeMap;
use std::sync::{PoisonError, RwLock};
use std::time::Duration;

use serde_json::{Value, json};
use zeron_proto::agent_tools::AgentToolPolicy;
use zeron_rpc::methods;

use crate::tools::{ToolDef, Tools};

mod agent;
mod computer;
mod connected;
mod notify_user;
mod open_url;
mod policy;
mod search_chats;
mod secure_input;
mod set_workspace;
mod sleep;

const NOT_A_COORDINATOR: &str =
    "This tool is for an Agent's coordinator chat; this chat is not one.";

/// How long server start waits for the engine's policy before defaulting.
const POLICY_TIMEOUT: Duration = Duration::from_secs(2);

/// What this server may expose. Decided once per server (one agent session).
#[derive(Default)]
pub struct Gate {
    state: RwLock<GateState>,
    /// The report the engine is owed once the agent is connected.
    report: connected::Report,
    /// This agent's hold on the desktop.
    computer: computer::Holder,
}

#[derive(Default)]
struct GateState {
    /// `Some` for an injected server; `None` (hand-run) filters nothing.
    policy: Option<AgentToolPolicy>,
    locked: BTreeMap<String, String>,
    /// The Agent this server's chat coordinates; its tools are listed only
    /// then.
    coordinator: Option<zeron_proto::agents::AgentRow>,
    /// Why the engine could not say whether it coordinates one
    /// ([`agent::Lookup::Unknown`]). Asked again while this is set.
    coordinator_unknown: Option<String>,
}

impl Gate {
    fn read(&self) -> std::sync::RwLockReadGuard<'_, GateState> {
        self.state.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, GateState> {
        self.state.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the engine injected this server into a harness run.
    pub fn injected(&self) -> bool {
        self.read().policy.is_some()
    }

    /// Apply `policy` (an injected server) or nothing (hand-run).
    pub fn set_policy(&self, policy: Option<AgentToolPolicy>) {
        self.write().policy = policy;
    }

    fn group_enabled(&self, group: policy::Group) -> bool {
        self.read()
            .policy
            .as_ref()
            .is_none_or(|p| policy::enabled(p, group))
    }

    /// Refuse `tool` with `reason` until [`Gate::unlock`]. It stays listed.
    pub fn lock(&self, tool: &str, reason: impl Into<String>) {
        self.write().locked.insert(tool.to_owned(), reason.into());
    }

    pub fn unlock(&self, tool: &str) {
        self.write().locked.remove(tool);
    }

    pub fn set_coordinator(&self, agent: Option<zeron_proto::agents::AgentRow>) {
        let mut state = self.write();
        state.coordinator = agent;
        state.coordinator_unknown = None;
    }

    fn coordinator(&self) -> Option<zeron_proto::agents::AgentRow> {
        self.read().coordinator.clone()
    }

    /// Take the engine's answer. One it could not give leaves the gate as
    /// it was, to be asked again ([`recheck_coordinator`]).
    fn settle_coordinator(&self, found: agent::Lookup) {
        match found {
            agent::Lookup::Agent(agent) => self.set_coordinator(Some(*agent)),
            agent::Lookup::NotOne { .. } => self.set_coordinator(None),
            agent::Lookup::Unknown { why } => self.write().coordinator_unknown = Some(why),
        }
    }

    /// Whether the engine has yet to say if this chat coordinates an Agent.
    fn coordinator_unknown(&self) -> bool {
        let state = self.read();
        state.coordinator.is_none() && state.coordinator_unknown.is_some()
    }

    /// Whether `tools/list` shows `tool`.
    pub fn listed(&self, tool: &str) -> bool {
        if agent::is_agent_tool(tool) && self.read().coordinator.is_none() {
            return false;
        }
        policy::group_of(tool).is_none_or(|group| self.group_enabled(group))
    }

    /// Why a call to `tool` is refused, if it is. Refused by name rather than
    /// only hidden, so a model that remembers the tool is told why.
    pub fn refusal(&self, tool: &str) -> Option<String> {
        if agent::is_agent_tool(tool) && self.read().coordinator.is_none() {
            return Some(match &self.read().coordinator_unknown {
                Some(why) => format!(
                    "Zeron could not tell whether this chat is an Agent's coordinator ({why}), so its coordinator tools are off. Try again shortly; if it keeps failing, tell the user."
                ),
                None => NOT_A_COORDINATOR.into(),
            });
        }
        if let Some(group) = policy::group_of(tool)
            && !self.group_enabled(group)
        {
            return Some(policy::disabled_message(group).to_owned());
        }
        self.read().locked.get(tool).cloned()
    }
}

/// Decide the gate for this process. Called once before serving.
pub async fn init(tools: &Tools) {
    let injected = tools.zeron.origin().chat_id.is_some();
    if injected {
        tools
            .agent
            .report
            .arm(std::env::var(zeron_proto::McpServer::RUN_ENV).ok());
    }
    init_with(tools, injected).await;
}

/// Decide the gate for one run's tools as the engine serves them itself
/// ([`crate::http`]), where no `zeron mcp` process starts and [`init`] never
/// runs. Called once, before the run's first request is answered.
pub async fn init_served(tools: &Tools) {
    computer::serve(tools);
    init_with(tools, tools.zeron.origin().chat_id.is_some()).await;
}

/// An injected server reads the device policy; an unreachable engine or an
/// unreadable reply means the defaults.
async fn init_with(tools: &Tools, injected: bool) {
    if injected {
        tools.agent.set_policy(Some(fetch_policy(tools).await));
        tools.agent.settle_coordinator(agent::lookup(tools).await);
    } else {
        tools.agent.set_policy(None);
    }
    computer::init(tools).await;
}

/// A start that could not learn whether this chat coordinates an Agent left
/// the coordinator's tools off: ask again, so one slow or failed answer does
/// not cost the session its tools. Called before each `tools/list` and
/// before a coordinator tool is refused.
pub async fn recheck_coordinator(tools: &Tools) {
    if tools.agent.coordinator_unknown() {
        tools.agent.settle_coordinator(agent::lookup(tools).await);
    }
}

/// The engine's policy for this device, or the defaults.
async fn fetch_policy(tools: &Tools) -> AgentToolPolicy {
    let fetched = tokio::time::timeout(
        POLICY_TIMEOUT,
        tools.zeron.call(methods::GET_AGENT_TOOL_POLICY, json!({})),
    )
    .await;
    match fetched {
        Ok(Ok(value)) => serde_json::from_value(value).unwrap_or_default(),
        Ok(Err(err)) => {
            tracing::debug!(error = %err, "agent tool policy unavailable; using defaults");
            AgentToolPolicy::default()
        }
        Err(_) => {
            tracing::debug!("agent tool policy timed out; using defaults");
            AgentToolPolicy::default()
        }
    }
}

/// The server is shutting down (stdin closed), or the run these tools were
/// served for has ended ([`crate::http`]). Called once after serving.
pub async fn finish(tools: &Tools) {
    computer::finish(tools).await;
}

/// The agent finished the MCP handshake (`notifications/initialized`), or
/// listed the tools without saying so: an injected server tells the engine
/// its session has it ([`connected`]).
pub fn agent_connected(tools: &Tools) {
    connected::reached(tools);
}

/// The engine started `run` on tools it serves ([`crate::http`]) and waits
/// to hear that its agent connected to them ([`connected`]).
pub fn expect_connected(tools: &Tools, run: &str) {
    connected::expect(tools, run);
}

/// Our tools, in listing order.
pub fn catalog() -> Vec<ToolDef> {
    let mut defs = vec![
        open_url::def(),
        notify_user::def(),
        search_chats::def(),
        sleep::def(),
        secure_input::def(),
        set_workspace::def(),
    ];
    defs.extend(agent::defs());
    defs.extend(computer::defs());
    #[cfg(test)]
    defs.push(probe::def());
    defs
}

pub fn handles(name: &str) -> bool {
    catalog().iter().any(|t| t.name == name)
}

/// Upstream's catalog plus ours, minus what the gate hides.
pub fn list(tools: &Tools, upstream: Vec<ToolDef>) -> Vec<ToolDef> {
    upstream
        .into_iter()
        .chain(catalog())
        .filter(|t| tools.agent.listed(t.name))
        .collect()
}

/// `Some` when the call is ours to answer: a refusal, or one of our tools.
pub async fn intercept(tools: &Tools, name: &str, args: &Value) -> Option<Result<Value, String>> {
    if agent::is_agent_tool(name) {
        recheck_coordinator(tools).await;
    }
    if let Some(reason) = tools.agent.refusal(name) {
        return Some(Err(reason));
    }
    if !handles(name) {
        return None;
    }
    Some(call(tools, name, args.clone()).await)
}

async fn call(tools: &Tools, name: &str, args: Value) -> Result<Value, String> {
    match name {
        open_url::NAME => open_url::call(tools, args).await,
        notify_user::NAME => notify_user::call(tools, args).await,
        search_chats::NAME => search_chats::call(tools, args).await,
        sleep::NAME => sleep::call(tools, args).await,
        secure_input::NAME => secure_input::call(tools, args).await,
        set_workspace::NAME => set_workspace::call(tools, args).await,
        name if agent::is_agent_tool(name) => match tools.agent.coordinator() {
            // Settings change while a session runs: use the current row.
            Some(cached) => {
                let current = match agent::lookup(tools).await {
                    agent::Lookup::Agent(current) => *current,
                    _ => cached,
                };
                agent::call(tools, &current, name, args).await
            }
            None => Err(NOT_A_COORDINATOR.into()),
        },
        name if computer::handles(name) => computer::call(tools, name, args).await,
        #[cfg(test)]
        probe::NAME => probe::call(tools, args).await,
        other => Err(format!("unknown tool: {other}")),
    }
}

/// `initialize` instructions: upstream's (or, without chat control, a text
/// that does not promise it), plus guidance for the groups that are on.
pub fn instructions(tools: &Tools, base: &str) -> String {
    let gate = &tools.agent;
    let mut text = if gate.group_enabled(policy::Group::ChatControl) {
        base.to_owned()
    } else {
        policy::WITHOUT_CHAT_CONTROL.to_owned()
    };
    if gate.injected() && gate.group_enabled(policy::Group::ChatHistory) {
        text.push_str(policy::CHAT_HISTORY_HINT);
    }
    if gate.injected() && gate.group_enabled(policy::Group::ComputerUse) {
        text.push_str(computer::HINT);
    }
    text.push_str(policy::CHAT_LINK_HINT);
    text
}

/// Move `structuredContent.images[]` (`{data, mimeType}`, base64) into MCP
/// image content blocks, and re-render the text block without them so the
/// model does not read the base64 as text.
pub fn lift_images(mut response: Value) -> Value {
    let Some(structured) = response
        .get_mut("structuredContent")
        .and_then(Value::as_object_mut)
    else {
        return response;
    };
    if !structured.get("images").is_some_and(Value::is_array) {
        return response;
    }
    let Some(Value::Array(images)) = structured.remove("images") else {
        return response;
    };
    let text = serde_json::to_string_pretty(structured).unwrap_or_default();
    let mut content = vec![json!({ "type": "text", "text": text })];
    content.extend(images.into_iter().filter_map(|image| {
        let data = image.get("data")?.as_str()?;
        let mime = image
            .get("mimeType")
            .and_then(Value::as_str)
            .unwrap_or("image/png");
        Some(json!({ "type": "image", "data": data, "mimeType": mime }))
    }));
    response["content"] = Value::Array(content);
    response
}

/// Test-only tool proving the extension path end to end.
#[cfg(test)]
mod probe {
    use super::*;

    pub const NAME: &str = "zz_probe";

    pub fn def() -> ToolDef {
        ToolDef {
            name: NAME,
            description: "Echo the engine's device id and the arguments.",
            input_schema: json!({ "type": "object", "properties": {} }),
        }
    }

    pub async fn call(tools: &Tools, args: Value) -> Result<Value, String> {
        let device = tools
            .zeron
            .local_device_id()
            .await
            .map_err(|e| e.to_string())?;
        Ok(json!({ "device": device, "args": args }))
    }
}

#[cfg(test)]
mod tests;
