//! Agent RPCs (`crate::agents`). Registry reads and settings work on any
//! device; everything that touches the home folder is answered by the host
//! (relay-forwardable with `targetDeviceId`).

use futures::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use zeron_proto::agent_ledger::LedgerOp;
use zeron_proto::agents::AgentPatch;
use zeron_rpc::{RpcError, RpcReply, methods, parse_params};

use super::{AgentHubs, watch_stream};
use crate::agents::CreateAgent;

pub fn handles(method: &str) -> bool {
    matches!(
        method,
        methods::CREATE_AGENT
            | methods::UPDATE_AGENT
            | methods::REORDER_AGENTS
            | methods::LIST_AGENTS
            | methods::WATCH_AGENTS
            | methods::AGENT_FOR_CHAT
            | methods::AGENT_DETAIL
            | methods::WATCH_AGENT_DETAIL
            | methods::AGENT_LEDGER
            | methods::AGENT_VERIFY
            | methods::AGENT_RUN_CHECK
            | methods::AGENT_ASK
            | methods::AGENT_ANSWER
            | methods::AGENT_DIRECTIVE
            | methods::REFRESH_AGENT
            | methods::READ_AGENT_MEMORY
            | methods::WRITE_AGENT_MEMORY
    )
}

/// Answered by the addressed device: the Agent host for the home folder, and
/// the worker chat's host for [`methods::AGENT_RUN_CHECK`].
pub fn forwardable(method: &str) -> bool {
    matches!(
        method,
        methods::CREATE_AGENT
            | methods::AGENT_DETAIL
            | methods::WATCH_AGENT_DETAIL
            | methods::AGENT_LEDGER
            | methods::AGENT_VERIFY
            | methods::AGENT_RUN_CHECK
            | methods::AGENT_ASK
            | methods::AGENT_ANSWER
            | methods::AGENT_DIRECTIVE
            | methods::REFRESH_AGENT
            | methods::READ_AGENT_MEMORY
            | methods::WRITE_AGENT_MEMORY
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentParams {
    agent_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateParams {
    agent_id: String,
    patch: AgentPatch,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReorderParams {
    agent_ids: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatParams {
    chat_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LedgerParams {
    agent_id: String,
    op: LedgerOp,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskParams {
    agent_id: String,
    task_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunCheckParams {
    chat_id: String,
    command: String,
    /// Refused unless it is the chat's own folder. Absent means that folder.
    #[serde(default)]
    cwd: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AskParams {
    agent_id: String,
    question: String,
    /// Two to four; a caller that sends fewer is told to ask in a message.
    #[serde(default)]
    options: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnswerParams {
    agent_id: String,
    item_id: String,
    answer: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DirectiveParams {
    agent_id: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MemoryParams {
    agent_id: String,
    path: String,
    #[serde(default)]
    text: Option<String>,
}

fn failed(err: impl std::fmt::Display) -> RpcError {
    RpcError::Failed(err.to_string())
}

pub async fn handle(hubs: &AgentHubs, method: &str, params: Value) -> Result<RpcReply, RpcError> {
    match method {
        methods::LIST_AGENTS => RpcReply::value(&json!({ "agents": hubs.workspace()?.agents() })),
        methods::WATCH_AGENTS => Ok(RpcReply::Stream(
            watch_stream(hubs.workspace()?.watch_agents())
                .map(|agents| json!({ "agents": agents }))
                .boxed(),
        )),
        methods::AGENT_FOR_CHAT => {
            let p: ChatParams = parse_params(params)?;
            let agents = hubs.workspace()?.agents();
            let agent = zeron_proto::agents::agent_for_chat(&agents, &p.chat_id);
            let mut reply = json!({ "agent": agent });
            // A chat that looks as though it should be one is told why not.
            if agent.is_none()
                && let Some(reason) = match hubs.agents() {
                    Ok(host) => host.not_coordinator_reason(&p.chat_id),
                    Err(_) => zeron_proto::agents::former_coordinator(&agents, &p.chat_id),
                }
            {
                reply["reason"] = json!(reason);
            }
            RpcReply::value(&reply)
        }
        methods::CREATE_AGENT => {
            let p: CreateAgent = parse_params(params)?;
            RpcReply::value(&hubs.agents()?.create(p).await.map_err(failed)?)
        }
        methods::UPDATE_AGENT => {
            let p: UpdateParams = parse_params(params)?;
            RpcReply::value(
                &hubs
                    .agents()?
                    .update(&p.agent_id, &p.patch)
                    .map_err(failed)?,
            )
        }
        methods::REORDER_AGENTS => {
            let p: ReorderParams = parse_params(params)?;
            let agents = hubs
                .workspace()?
                .reorder_agents(&p.agent_ids)
                .map_err(failed)?;
            RpcReply::value(&json!({ "agents": agents }))
        }
        methods::AGENT_DETAIL => {
            let p: AgentParams = parse_params(params)?;
            RpcReply::value(&hubs.agents()?.detail(&p.agent_id).map_err(failed)?)
        }
        methods::WATCH_AGENT_DETAIL => {
            let p: AgentParams = parse_params(params)?;
            let host = hubs.agents()?.clone();
            // Fail now for an Agent this device does not host.
            host.detail(&p.agent_id).map_err(failed)?;
            let agent_id = p.agent_id;
            Ok(RpcReply::Stream(
                watch_stream(host.watch_changes())
                    .filter_map(move |_| {
                        let detail = host.detail(&agent_id).ok();
                        async move { detail.and_then(|d| serde_json::to_value(d).ok()) }
                    })
                    .boxed(),
            ))
        }
        methods::AGENT_LEDGER => {
            let p: LedgerParams = parse_params(params)?;
            let (task, ledger) = hubs
                .agents()?
                .ledger_op(&p.agent_id, p.op)
                .map_err(failed)?;
            RpcReply::value(&json!({ "task": task, "summary": ledger.summary() }))
        }
        methods::AGENT_VERIFY => {
            let p: TaskParams = parse_params(params)?;
            RpcReply::value(
                &hubs
                    .agents()?
                    .verify(&p.agent_id, &p.task_id)
                    .await
                    .map_err(failed)?,
            )
        }
        methods::AGENT_RUN_CHECK => {
            let p: RunCheckParams = parse_params(params)?;
            let workspace = hubs.workspace()?;
            let chat = workspace
                .chat(&p.chat_id)
                .map_err(failed)?
                .ok_or_else(|| RpcError::Failed(format!("no chat {}", p.chat_id)))?;
            let host = workspace.device_id().to_owned();
            let scratch = match hubs.runs() {
                Ok(sessions) => sessions.scratch_root(),
                Err(_) => crate::repos::home_dir().join(".zeron").join("scratch"),
            };
            let result = crate::agents::run_hosted_check(
                &host,
                &chat,
                &p.command,
                p.cwd.as_deref(),
                &scratch,
            )
            .await
            .map_err(failed)?;
            RpcReply::value(&result)
        }
        methods::AGENT_ASK => {
            let p: AskParams = parse_params(params)?;
            RpcReply::value(
                &hubs
                    .agents()?
                    .ask(&p.agent_id, &p.question, p.options)
                    .map_err(failed)?,
            )
        }
        methods::AGENT_ANSWER => {
            let p: AnswerParams = parse_params(params)?;
            RpcReply::value(
                &hubs
                    .agents()?
                    .answer(&p.agent_id, &p.item_id, &p.answer)
                    .map_err(failed)?,
            )
        }
        methods::AGENT_DIRECTIVE => {
            let p: DirectiveParams = parse_params(params)?;
            let host = hubs.agents()?;
            let agent = hubs
                .workspace()?
                .agent(&p.agent_id)
                .ok_or_else(|| RpcError::BadParams(format!("no agent {}", p.agent_id)))?;
            if p.text.trim().is_empty() {
                return Err(RpcError::BadParams("text is empty".into()));
            }
            host.send_directive(&agent, &p.text).await.map_err(failed)?;
            RpcReply::value(&json!({}))
        }
        methods::REFRESH_AGENT => {
            let p: AgentParams = parse_params(params)?;
            // Move reply delivery before the archive publish. The archive
            // watcher drops watches aimed at the archived chat, and it can
            // run as soon as that publish lands.
            let outcome = hubs.agents()?.refresh(&p.agent_id).map_err(failed)?;
            let sleeps = hubs.sleeps()?;
            sleeps
                .retarget_replies(&outcome.previous_chat_id, &outcome.agent.chat_id)
                .map_err(failed)?;
            // Before archive: archive cancels a sleep still keyed to the old chat.
            sleeps
                .retarget_sleep(&outcome.previous_chat_id, &outcome.agent.chat_id)
                .map_err(failed)?;
            hubs.workspace()?
                .set_chat_archived(&outcome.previous_chat_id, true)
                .map_err(failed)?;
            RpcReply::value(&json!({
                "agent": outcome.agent,
                "previousChatId": outcome.previous_chat_id,
                "chatId": outcome.agent.chat_id,
            }))
        }
        methods::READ_AGENT_MEMORY => {
            let p: MemoryParams = parse_params(params)?;
            let text = hubs
                .agents()?
                .read_memory(&p.agent_id, &p.path)
                .map_err(failed)?;
            RpcReply::value(&json!({ "path": p.path, "text": text }))
        }
        methods::WRITE_AGENT_MEMORY => {
            let p: MemoryParams = parse_params(params)?;
            let text = p
                .text
                .ok_or_else(|| RpcError::BadParams("text is required".into()))?;
            hubs.agents()?
                .write_memory(&p.agent_id, &p.path, &text)
                .map_err(failed)?;
            RpcReply::value(&json!({}))
        }
        other => Err(RpcError::UnknownMethod(other.into())),
    }
}
