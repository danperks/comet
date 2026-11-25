//! Coordinator tools: what an Agent's coordinator chat gets on top of the
//! chat tools (docs/plans/2026-10-24-agents.md). Listed only when the server
//! speaks for a chat that is an Agent's coordinator ([`super::Gate`]).
//!
//! The ledger, checks and questions live on the Agent's host and are reached
//! through the engine's Agent RPCs; `start_worker` composes `create_chat`
//! (a side chat — a fresh worktree, or a projectless chat on a named device —
//! with a pushed reply) with the ledger's attempt record, checking the limits
//! first so a refused start never leaves a chat behind.

use serde_json::{Value, json};
use zeron_proto::agent_ledger::{Ledger, LedgerOp, TaskStatus};
use zeron_proto::agents::{
    AgentDetail, AgentRow, MAX_PROMPT_OPTIONS, MIN_PROMPT_OPTIONS, prompt_options, worker_brief,
};
use zeron_rpc::{RpcError, methods};

use crate::tools::{ToolDef, Tools};

pub const AGENT_STATUS: &str = "agent_status";
pub const TASK_CREATE: &str = "task_create";
pub const TASK_UPDATE: &str = "task_update";
pub const TASK_LIST: &str = "task_list";
pub const START_WORKER: &str = "start_worker";
pub const VERIFY_TASK: &str = "verify_task";
pub const FINISH_TASK: &str = "finish_task";
pub const ASK_HUMAN: &str = "ask_human";

pub const NAMES: [&str; 8] = [
    AGENT_STATUS,
    TASK_CREATE,
    TASK_UPDATE,
    TASK_LIST,
    START_WORKER,
    VERIFY_TASK,
    FINISH_TASK,
    ASK_HUMAN,
];

pub fn is_agent_tool(name: &str) -> bool {
    NAMES.contains(&name)
}

/// How long the engine has to say which Agent a chat coordinates.
const LOOKUP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// What the engine says about the chat this server speaks for.
#[derive(Debug, PartialEq)]
pub enum Lookup {
    /// It coordinates this Agent.
    Agent(Box<AgentRow>),
    /// It coordinates none. `why`, for a chat that looks as though it should
    /// (it used to, or it runs in an Agent's home folder).
    NotOne { why: Option<String> },
    /// The engine gave no answer to go on, and `why`: this chat may well be
    /// a coordinator. Asked again at the next listing or call.
    Unknown { why: String },
}

/// Ask the engine which Agent this server's chat coordinates: at server
/// start, and again before each coordinator tool runs. Whatever leaves a
/// chat that may be a coordinator without its tools is logged with the
/// reason, since they vanish from `tools/list` with nothing else to show
/// for it.
pub async fn lookup(tools: &Tools) -> Lookup {
    let Some(chat_id) = tools.zeron.origin().chat_id.clone() else {
        return Lookup::NotOne { why: None };
    };
    let asked = tokio::time::timeout(
        LOOKUP_TIMEOUT,
        tools
            .zeron
            .call_rpc(methods::AGENT_FOR_CHAT, json!({ "chatId": chat_id })),
    )
    .await;
    let found = match asked {
        Ok(Ok(reply)) => read_lookup(&reply),
        // An engine from before Agents has none to coordinate.
        Ok(Err(RpcError::UnknownMethod(_))) => Lookup::NotOne { why: None },
        Ok(Err(err)) => Lookup::Unknown {
            why: format!("the engine did not say which Agent this chat coordinates: {err}"),
        },
        Err(_) => Lookup::Unknown {
            why: format!(
                "the engine did not say which Agent this chat coordinates within {}s",
                LOOKUP_TIMEOUT.as_secs()
            ),
        },
    };
    match &found {
        Lookup::Unknown { why } => tracing::warn!(
            chat = %chat_id,
            reason = %why,
            "agent tools: no coordinator tools for this chat until the engine answers"
        ),
        Lookup::NotOne { why: Some(why) } => tracing::warn!(
            chat = %chat_id,
            reason = %why,
            "agent tools: this chat gets no coordinator tools"
        ),
        Lookup::NotOne { why: None } | Lookup::Agent(_) => {}
    }
    found
}

/// An `AgentForChat` reply: `{ agent: AgentRow | null, reason? }`.
fn read_lookup(reply: &Value) -> Lookup {
    match reply.get("agent") {
        Some(Value::Null) => Lookup::NotOne {
            why: reply
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_owned),
        },
        Some(row) => match serde_json::from_value::<AgentRow>(row.clone()) {
            Ok(agent) => Lookup::Agent(Box::new(agent)),
            Err(err) => Lookup::Unknown {
                why: format!(
                    "the engine's row for Agent {} can't be read by this build: {err}",
                    row.get("id").and_then(Value::as_str).unwrap_or("(no id)")
                ),
            },
        },
        None => Lookup::Unknown {
            why: format!("the engine's AgentForChat reply names no `agent`: {reply}"),
        },
    }
}

fn str_array() -> Value {
    json!({ "type": "array", "items": { "type": "string" } })
}

pub fn defs() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: AGENT_STATUS,
            description: "Your Agent's current state from Zeron: settings, every open task with its status and worker, tasks ready to start, and the decision waiting on the user if one is open. Call it at the start of a session and after a compaction.",
            input_schema: json!({ "type": "object", "properties": {} }),
        },
        ToolDef {
            name: TASK_CREATE,
            description: "Add a task to your ledger. Write the brief so a worker who knows only the brief and the code can do it. Give a check command (a test, build or script, run by Zeron in the worker's folder) whenever one can prove the result.",
            input_schema: json!({
                "type": "object",
                "required": ["title"],
                "properties": {
                    "title": { "type": "string" },
                    "brief": { "type": "string", "description": "What to do and why, with the context the worker needs." },
                    "acceptance": { "type": "string", "description": "How you will judge it done." },
                    "check": { "type": "string", "description": "A shell command Zeron runs in the worker's folder (its worktree, or on its device) that exits 0 when the task is done." },
                    "project": { "type": "string", "description": "Project id, name or path. Defaults to your only project." },
                    "dependsOn": str_array(),
                    "ownedPaths": str_array(),
                }
            }),
        },
        ToolDef {
            name: TASK_UPDATE,
            description: "Change a task: its text, check, dependencies, notes, PR, or status (pending, review, blocked, done, cancelled). Use finish_task to end a worker's attempt.",
            input_schema: json!({
                "type": "object",
                "required": ["id"],
                "properties": {
                    "id": { "type": "string" },
                    "title": { "type": "string" },
                    "brief": { "type": "string" },
                    "acceptance": { "type": "string" },
                    "check": { "type": "string", "description": "\"\" clears it." },
                    "dependsOn": str_array(),
                    "ownedPaths": str_array(),
                    "status": { "type": "string", "enum": ["pending", "review", "blocked", "done", "cancelled"] },
                    "notes": { "type": "string" },
                    "prUrl": { "type": "string" },
                }
            }),
        },
        ToolDef {
            name: TASK_LIST,
            description: "Every task in your ledger, with attempts and check results.",
            input_schema: json!({ "type": "object", "properties": {} }),
        },
        ToolDef {
            name: START_WORKER,
            description: "Start a worker on a task. Its final message is delivered to you when its turn ends, so end your turn after starting workers; do not wait or poll. Without device: a side chat in a fresh git worktree of the task's project (base selects the ref; do not pass cwd). With device (id or name): a projectless side chat on that device, with no project and no worktree. The project source is not copied there. Pass cwd only with device, and only for a folder that already exists on that machine; omit it and the host uses a scratch folder. Do not combine device with base. Refused past your worker limit, for a task with unfinished dependencies, or once its attempts are used up.",
            input_schema: json!({
                "type": "object",
                "required": ["taskId"],
                "properties": {
                    "taskId": { "type": "string" },
                    "note": { "type": "string", "description": "Extra instructions for this attempt (what went wrong last time, a hint)." },
                    "harness": { "type": "string", "description": "Override the worker harness (see list_harnesses on the device)." },
                    "model": { "type": "string" },
                    "base": { "type": "string", "description": "Branch or ref the worktree starts from. Default: the project's current checkout. Not with device." },
                    "device": { "type": "string", "description": "Device id or name. The worker runs there without a copy of the project. Not with base." },
                    "cwd": { "type": "string", "description": "Folder that already exists on device (an install or a service dir). Omit for a scratch folder the host creates. Only with device." },
                }
            }),
        },
        ToolDef {
            name: VERIFY_TASK,
            description: "Run the task's check in its latest worker's folder (Zeron runs it, not the worker) and record the result. A worker on this machine is checked here; a worker on another device is checked on that device. Use it before finish_task with done.",
            input_schema: json!({
                "type": "object",
                "required": ["taskId"],
                "properties": { "taskId": { "type": "string" } }
            }),
        },
        ToolDef {
            name: FINISH_TASK,
            description: "End the current worker's attempt with your verdict. done: verified. pending: send it back (start_worker again with a note, or message the worker). review: waiting on a person. blocked: stuck. cancelled: no longer wanted.",
            input_schema: json!({
                "type": "object",
                "required": ["taskId", "status"],
                "properties": {
                    "taskId": { "type": "string" },
                    "status": { "type": "string", "enum": ["done", "pending", "review", "blocked", "cancelled"] },
                    "outcome": { "type": "string", "description": "One line: why." },
                }
            }),
        },
        ToolDef {
            name: ASK_HUMAN,
            description: "Put a decision to the user: a question and the 2–4 options to pick from. Use it only for a genuine choice between options that you cannot make yourself. It shows in this chat as buttons, with a notification, and the Agent reads \"Needs you\" until the user picks, types another answer, or sends you a message. Their answer arrives as their message. Asking again replaces a prompt still open. For anything that is not a choice between options (an open question, a status update, a request for information), write it in a normal message and end your turn.",
            input_schema: json!({
                "type": "object",
                "required": ["question", "options"],
                "properties": {
                    "question": { "type": "string", "description": "The decision, with what the user needs to make it." },
                    "options": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": MIN_PROMPT_OPTIONS,
                        "maxItems": MAX_PROMPT_OPTIONS,
                        "description": "The choices, each short enough for a button. The user can also type a different answer.",
                    },
                }
            }),
        },
    ]
}

fn text(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn strings(args: &Value, key: &str) -> Option<Vec<String>> {
    args.get(key).and_then(Value::as_array).map(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    })
}

fn required(args: &Value, key: &str) -> Result<String, String> {
    text(args, key).ok_or_else(|| format!("{key} is required"))
}

async fn detail(tools: &Tools, agent: &AgentRow) -> Result<AgentDetail, String> {
    let reply = tools
        .zeron
        .call(methods::AGENT_DETAIL, json!({ "agentId": agent.id }))
        .await
        .map_err(|e| e.to_string())?;
    serde_json::from_value(reply).map_err(|e| format!("unexpected AgentDetail: {e}"))
}

async fn ledger_op(tools: &Tools, agent: &AgentRow, op: LedgerOp) -> Result<Value, String> {
    tools
        .zeron
        .call(
            methods::AGENT_LEDGER,
            json!({ "agentId": agent.id, "op": op }),
        )
        .await
        .map_err(|e| e.to_string())
}

/// A project reference as a space id: the Agent's own projects first, by id,
/// name or path; omitted means the only one.
async fn project_id(
    tools: &Tools,
    agent: &AgentRow,
    key: Option<String>,
) -> Result<Option<String>, String> {
    let Some(key) = key else {
        return Ok(match agent.space_ids.as_slice() {
            [only] => Some(only.clone()),
            _ => None,
        });
    };
    if agent.space_ids.contains(&key) {
        return Ok(Some(key));
    }
    let space = tools
        .zeron
        .resolve_space(&key)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Some(space.id))
}

pub async fn call(
    tools: &Tools,
    agent: &AgentRow,
    name: &str,
    args: Value,
) -> Result<Value, String> {
    match name {
        AGENT_STATUS => {
            let detail = detail(tools, agent).await?;
            let ledger = &detail.ledger;
            Ok(json!({
                "agent": {
                    "name": agent.name,
                    "autonomy": agent.autonomy,
                    "limits": agent.limits,
                    "projects": agent.space_ids,
                    "home": agent.home,
                    "state": agent.state,
                },
                "tasks": ledger.summary(),
                "readyToStart": ledger.ready().iter().map(|t| &t.id).collect::<Vec<_>>(),
                "running": ledger.running().iter().map(|t| json!({
                    "task": t.id,
                    "worker": t.live_attempt().map(|a| &a.chat_id),
                })).collect::<Vec<_>>(),
                "waitingOnUser": detail.inbox.iter().filter(|i| i.is_open()).map(|i| json!({
                    "question": i.question,
                    "askedAt": i.created_at,
                })).collect::<Vec<_>>(),
            }))
        }
        TASK_CREATE => {
            let space_id = project_id(tools, agent, text(&args, "project")).await?;
            ledger_op(
                tools,
                agent,
                LedgerOp::Create {
                    title: required(&args, "title")?,
                    brief: text(&args, "brief").unwrap_or_default(),
                    acceptance: text(&args, "acceptance").unwrap_or_default(),
                    check: text(&args, "check"),
                    space_id,
                    depends_on: strings(&args, "dependsOn").unwrap_or_default(),
                    owned_paths: strings(&args, "ownedPaths").unwrap_or_default(),
                },
            )
            .await
        }
        TASK_UPDATE => {
            let status = text(&args, "status")
                .map(|raw| TaskStatus::parse(&raw).ok_or_else(|| format!("unknown status {raw:?}")))
                .transpose()?;
            ledger_op(
                tools,
                agent,
                LedgerOp::Update {
                    id: required(&args, "id")?,
                    title: text(&args, "title"),
                    brief: text(&args, "brief"),
                    acceptance: text(&args, "acceptance"),
                    check: args.get("check").and_then(Value::as_str).map(str::to_owned),
                    depends_on: strings(&args, "dependsOn"),
                    owned_paths: strings(&args, "ownedPaths"),
                    status,
                    notes: text(&args, "notes"),
                    pr_url: args.get("prUrl").and_then(Value::as_str).map(str::to_owned),
                },
            )
            .await
        }
        TASK_LIST => Ok(json!({ "tasks": detail(tools, agent).await?.ledger.tasks })),
        START_WORKER => start_worker(tools, agent, &args).await,
        VERIFY_TASK => tools
            .zeron
            .call(
                methods::AGENT_VERIFY,
                json!({ "agentId": agent.id, "taskId": required(&args, "taskId")? }),
            )
            .await
            .map_err(|e| e.to_string()),
        FINISH_TASK => {
            let raw = required(&args, "status")?;
            let status =
                TaskStatus::parse(&raw).ok_or_else(|| format!("unknown status {raw:?}"))?;
            ledger_op(
                tools,
                agent,
                LedgerOp::FinishAttempt {
                    id: required(&args, "taskId")?,
                    status,
                    outcome: text(&args, "outcome"),
                },
            )
            .await
        }
        ASK_HUMAN => {
            let question = required(&args, "question")?;
            // Refused here as the host would, before anything is written.
            let options = prompt_options(strings(&args, "options").unwrap_or_default())?;
            let item = tools
                .zeron
                .call(
                    methods::AGENT_ASK,
                    json!({ "agentId": agent.id, "question": question, "options": options }),
                )
                .await
                .map_err(|e| e.to_string())?;
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .ok_or("the question was not recorded")?;
            // A banner on the user's devices; it opens this chat, where the
            // prompt is.
            let title: String = format!("{} needs you", agent.name)
                .chars()
                .take(80)
                .collect();
            let body: String = question.chars().take(240).collect();
            let _ = tools
                .zeron
                .call(
                    methods::NOTIFY_USER,
                    json!({ "title": title, "body": body, "urgency": "high", "sessionId": agent.chat_id }),
                )
                .await;
            Ok(Value::String(zeron_proto::agent_messages::asked_reply(id)))
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

/// What [`prepare_worker`] decided. Owned so the prepare frame can drop
/// before `create_chat` runs.
struct PreparedWorker {
    task_id: String,
    create: Value,
    overlaps: Vec<String>,
    /// The caller passed `device`. The result then names the device
    /// `create_chat` resolved.
    aimed_at_device: bool,
}

/// Check the limits, then create the worker, then record the attempt.
///
/// Preparing the payload and launching the chat are separate frames.
/// `create_chat` already fills a debug test thread; keeping the prepare
/// locals on that same stack overflows it.
async fn start_worker(tools: &Tools, agent: &AgentRow, args: &Value) -> Result<Value, String> {
    let prepared = prepare_worker(tools, agent, args).await?;
    launch_worker(tools, agent, prepared).await
}

async fn prepare_worker(
    tools: &Tools,
    agent: &AgentRow,
    args: &Value,
) -> Result<PreparedWorker, String> {
    let task_id = required(args, "taskId")?;
    if agent.state != zeron_proto::agents::AgentState::Active {
        return Err(
            "This Agent is paused: the user has stopped new work. Tell them what you would do next, and end your turn."
                .into(),
        );
    }
    let detail = detail(tools, agent).await?;
    let ledger: &Ledger = &detail.ledger;
    let task = ledger
        .task(&task_id)
        .ok_or_else(|| format!("no task {task_id} (task_list shows them)"))?
        .clone();
    if task.status.is_closed() {
        return Err(format!(
            "{task_id} is {}",
            task.status.label().to_lowercase()
        ));
    }
    if task.live_attempt().is_some() {
        return Err(format!("{task_id} already has a worker on it"));
    }
    if !ledger.deps_done(&task) {
        return Err(format!("{task_id} depends on tasks that are not done yet"));
    }
    if task.attempts.len() as u32 >= agent.limits.attempts_per_task {
        return Err(format!(
            "{task_id} has used all {} attempts; rethink it, split it, or ask the user",
            agent.limits.attempts_per_task
        ));
    }
    let running = ledger.running().len() as u32;
    if running >= agent.limits.width {
        return Err(format!(
            "{running} of {} workers are running; wait for their replies (end your turn) before starting another",
            agent.limits.width
        ));
    }
    let device = text(args, "device");
    let cwd = text(args, "cwd");
    let base = text(args, "base");
    if device.is_some() && base.is_some() {
        return Err(
            "device and base can't be combined: base starts a project worktree, and a device-targeted worker has no checkout"
                .into(),
        );
    }
    if device.is_none() && cwd.is_some() {
        return Err(
            "cwd is only for a worker aimed at a device; omit it to start in a worktree of the task's project"
                .into(),
        );
    }
    // A project pins the chat to that project's device. A device-targeted
    // worker names the device instead and does not get a checkout.
    let space_id = if device.is_none() {
        Some(
            task.space_id
                .clone()
                .or_else(|| match agent.space_ids.as_slice() {
                    [only] => Some(only.clone()),
                    _ => None,
                })
                .ok_or_else(|| format!("{task_id} names no project; set one with task_update"))?,
        )
    } else {
        None
    };
    let defaults = agent.worker_defaults.as_ref().unwrap_or(&agent.coordinator);
    let harness = text(args, "harness").unwrap_or_else(|| defaults.harness.as_str().to_owned());
    let model = text(args, "model").or_else(|| {
        // The coordinator's model only fits workers on the same harness.
        (harness == defaults.harness.as_str())
            .then(|| defaults.model.clone())
            .flatten()
    });
    let home = agent.home.clone().unwrap_or_default();
    let on_device = match &device {
        Some(key) => Some(device_label(tools, key).await),
        None => None,
    };
    let brief = worker_brief(
        agent,
        &task,
        &home,
        text(args, "note").as_deref(),
        on_device.as_deref(),
    );
    // A device-targeted worker does not share the checkout, so path overlap
    // with a worktree worker is not a merge warning.
    let overlaps = if device.is_none() {
        ledger.overlaps(&task)
    } else {
        Vec::new()
    };
    let mut create = json!({
        "kind": "side",
        "harness": harness,
        "title": format!("{}: {}", task.id, task.title),
        "prompt": brief,
        "reply": "push",
        "sandbox": match defaults.sandbox {
            zeron_proto::SandboxLevel::ReadOnly => "read-only",
            zeron_proto::SandboxLevel::WorkspaceWrite => "workspace-write",
            zeron_proto::SandboxLevel::DangerFullAccess => "danger-full-access",
        },
    });
    if let Some(device) = &device {
        create["device"] = json!(device);
        if let Some(cwd) = &cwd {
            create["cwd"] = json!(cwd);
        }
    } else if let Some(space_id) = space_id {
        create["project"] = json!(space_id);
        create["worktree"] = json!({ "base": base.unwrap_or_else(|| "HEAD".into()) });
    }
    if let Some(model) = model {
        create["model"] = json!(model);
    }
    Ok(PreparedWorker {
        task_id,
        create,
        overlaps,
        aimed_at_device: device.is_some(),
    })
}

async fn launch_worker(
    tools: &Tools,
    agent: &AgentRow,
    prepared: PreparedWorker,
) -> Result<Value, String> {
    let PreparedWorker {
        task_id,
        create,
        overlaps,
        aimed_at_device,
    } = prepared;
    let created = tools
        .create_chat_json(create)
        .await
        .map_err(|e| format!("could not start the worker: {e}"))?;
    let chat_id = created["chatId"]
        .as_str()
        .ok_or("the worker chat has no id")?
        .to_owned();
    if let Err(err) = ledger_op(
        tools,
        agent,
        LedgerOp::StartAttempt {
            id: task_id.clone(),
            chat_id: chat_id.clone(),
        },
    )
    .await
    {
        // Lost a race with another start: take the worker back down.
        let _ = tools
            .zeron
            .mutate(json!({ "op": "setChatArchived", "chatId": chat_id, "archived": true }))
            .await;
        let _ = tools
            .zeron
            .queue_command(&chat_id, &zeron_doc::SessionCommandPayload::Interrupt {})
            .await;
        return Err(err);
    }
    let mut result = json!({
        "task": task_id,
        "worker": chat_id,
        "kind": created["kind"],
        "note": "The worker's final message will be delivered to you when its turn ends. End your turn now unless you have other tasks to start.",
    });
    if let Some(worktree) = created.get("worktree").filter(|value| !value.is_null()) {
        result["worktree"] = worktree.clone();
    }
    if aimed_at_device {
        result["device"] = created["deviceId"].clone();
    }
    if !overlaps.is_empty() {
        result["warning"] = json!(format!(
            "Running tasks {} expect to change overlapping paths; their merges may conflict.",
            overlaps.join(", ")
        ));
    }
    Ok(result)
}

/// The name a brief should use for `key` (an id or a name). The id is what
/// `create_chat` resolves; the brief speaks the name when we know it.
async fn device_label(tools: &Tools, key: &str) -> String {
    let Ok(devices) = tools.zeron.devices().await else {
        return key.to_owned();
    };
    devices
        .iter()
        .find(|device| device.id == key)
        .or_else(|| {
            devices
                .iter()
                .find(|device| device.name.eq_ignore_ascii_case(key))
        })
        .map(|device| device.name.clone())
        .unwrap_or_else(|| key.to_owned())
}
