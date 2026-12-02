//! Demo Agents: three registry rows (one waiting on the user, one working,
//! one paused), and the host side of the Agent RPCs for them (ledger, Needs
//! you, memory) so the Agent screens run without an engine.

use std::collections::HashMap;
use std::sync::Mutex;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use zeron_proto::agent_ledger::{Attempt, CheckResult, Ledger, Task, TaskStatus};
use zeron_proto::agents::{
    AgentDetail, AgentLimits, AgentPatch, AgentRow, AgentState, Autonomy, InboxItem,
};
use zeron_proto::chat_wait::{ChatWait, FinishedChat, ReplyMode, TurnEnd};
use zeron_proto::{ChatConfig, HarnessId, ReasoningLevel, SandboxLevel};
use zeron_rpc::methods as m;

use super::fixtures::{MAC, VPS};
use crate::client::{ClientInner, ms};
use crate::error::{ClientError, Result};
use crate::lock;

pub(crate) const RELEASE: &str = "agent-release";
pub(crate) const TRIAGE: &str = "agent-triage";
pub(crate) const DOCS: &str = "agent-docs";

pub(crate) const RELEASE_CHAT: &str = "chat-agent-release";
pub(crate) const TRIAGE_CHAT: &str = "chat-agent-triage";
pub(crate) const DOCS_CHAT: &str = "chat-agent-docs";
pub(crate) const WORKER_FLAKY: &str = "chat-agent-w-flaky";
pub(crate) const WORKER_CATALOG: &str = "chat-agent-w-catalog";
pub(crate) const WORKER_TRIAGE: &str = "chat-agent-w-triage";
pub(crate) const WORKER_LINKS: &str = "chat-agent-w-links";
pub(crate) const WORKER_NOTES: &str = "chat-agent-w-notes";

const MIN: i64 = 60_000;
const HOUR: i64 = 60 * MIN;
const DAY: i64 = 24 * HOUR;

/// The tasks' worker chats, titled as `start_worker` titles them.
pub(crate) const FLAKY_TITLE: &str = "t-2: Fix the flaky relay reconnect test";
pub(crate) const CATALOG_TITLE: &str = "t-4: Bump the model catalog snapshot";
pub(crate) const LINKS_TITLE: &str =
    "t-7: Rewrite the changelog's relative links so they survive the tagged release tree";
pub(crate) const NOTES_TITLE: &str = "t-8: Draft the 0.3 release notes from the merged PR titles";

fn coordinator() -> ChatConfig {
    ChatConfig {
        harness: HarnessId::ClaudeCode,
        model: Some("claude-opus-5".into()),
        reasoning: Some(ReasoningLevel::High),
        model_options: Default::default(),
        sandbox: SandboxLevel::WorkspaceWrite,
        access: Default::default(),
        plan: false,
    }
}

pub(crate) fn rows(now: i64) -> Vec<AgentRow> {
    let row =
        |id: &str, name: &str, device: &str, spaces: &[&str], chat: &str, ago: i64| AgentRow {
            id: id.into(),
            name: name.into(),
            icon: None,
            tint: None,
            device_id: device.into(),
            space_ids: spaces.iter().map(|s| (*s).to_owned()).collect(),
            chat_id: chat.into(),
            coordinator: coordinator(),
            worker_defaults: None,
            autonomy: Autonomy::Pragmatic,
            limits: AgentLimits::default(),
            connectors: Vec::new(),
            state: AgentState::Active,
            open_questions: 0,
            home: Some(format!("~/.zeron/agents/{id}")),
            order_key: None,
            previous_chat_ids: Vec::new(),
            created_at: ms(now - ago),
        };
    vec![
        AgentRow {
            open_questions: 1,
            icon: Some("rocket".into()),
            tint: Some("orange".into()),
            ..row(
                RELEASE,
                "Release train",
                MAC,
                &["space-zeron", "space-mobile"],
                RELEASE_CHAT,
                3 * DAY,
            )
        },
        AgentRow {
            autonomy: Autonomy::Autonomous,
            icon: Some("bug".into()),
            tint: Some("teal".into()),
            ..row(
                TRIAGE,
                "Issue triage",
                VPS,
                &["space-edge"],
                TRIAGE_CHAT,
                2 * DAY,
            )
        },
        AgentRow {
            state: AgentState::Paused,
            autonomy: Autonomy::Cautious,
            icon: Some("notebook".into()),
            tint: Some("violet".into()),
            ..row(DOCS, "Docs gardener", MAC, &["space-zeron"], DOCS_CHAT, DAY)
        },
    ]
}

fn check(passed: bool, exit: i32, tail: &str, at: DateTime<Utc>) -> CheckResult {
    CheckResult {
        command: "cargo test -p zeron-client".into(),
        cwd: "~/.zeron/worktrees/zeron/zeron-relay-flake".into(),
        exit_code: Some(exit),
        passed,
        tail: tail.into(),
        ran_at: at,
        duration_ms: 48_000,
    }
}

fn task(id: &str, title: &str, status: TaskStatus, attempts: Vec<Attempt>, at: i64) -> Task {
    Task {
        id: id.into(),
        title: title.into(),
        brief: String::new(),
        acceptance: String::new(),
        check: Some("cargo test -p zeron-client".into()),
        space_id: Some("space-zeron".into()),
        depends_on: Vec::new(),
        owned_paths: Vec::new(),
        status,
        attempts,
        notes: String::new(),
        pr_url: None,
        created_at: ms(at),
        updated_at: ms(at),
    }
}

fn attempt(chat: &str, started: i64, ended: Option<i64>, check: Option<CheckResult>) -> Attempt {
    Attempt {
        chat_id: chat.into(),
        started_at: ms(started),
        ended_at: ended.map(ms),
        outcome: ended.map(|_| "Sent back: the check failed".into()),
        check,
    }
}

fn release_detail(now: i64) -> AgentDetail {
    let tasks = vec![
        task(
            "t-1",
            "Write the 0.3 changelog",
            TaskStatus::Done,
            vec![attempt(
                "chat-agent-w-changelog",
                now - 5 * HOUR,
                Some(now - 4 * HOUR),
                Some(check(
                    true,
                    0,
                    "test result: ok. 214 passed",
                    ms(now - 4 * HOUR),
                )),
            )],
            now - DAY,
        ),
        task(
            "t-2",
            "Fix the flaky relay reconnect test",
            TaskStatus::Running,
            vec![
                attempt(
                    "chat-agent-w-flaky-1",
                    now - 3 * HOUR,
                    Some(now - 2 * HOUR),
                    Some(check(
                        false,
                        101,
                        "test live::relay::reconnects_after_drop ... FAILED",
                        ms(now - 2 * HOUR),
                    )),
                ),
                attempt(WORKER_FLAKY, now - 40 * MIN, None, None),
            ],
            now - DAY,
        ),
        task(
            "t-3",
            "Cut the release branch and tag",
            TaskStatus::Pending,
            Vec::new(),
            now - DAY,
        ),
        task(
            "t-4",
            "Bump the model catalog snapshot",
            TaskStatus::Review,
            vec![attempt(
                WORKER_CATALOG,
                now - 2 * HOUR,
                Some(now - 90 * MIN),
                Some(check(
                    true,
                    0,
                    "test result: ok. 37 passed",
                    ms(now - 90 * MIN),
                )),
            )],
            now - DAY,
        ),
        task(
            "t-5",
            "Notarize the macOS build",
            TaskStatus::Blocked,
            vec![
                attempt(
                    "chat-agent-w-notary-1",
                    now - 6 * HOUR,
                    Some(now - 5 * HOUR),
                    None,
                ),
                attempt(
                    "chat-agent-w-notary-2",
                    now - 5 * HOUR,
                    Some(now - 4 * HOUR),
                    None,
                ),
                attempt(
                    "chat-agent-w-notary-3",
                    now - 4 * HOUR,
                    Some(now - 3 * HOUR),
                    None,
                ),
            ],
            now - DAY,
        ),
        task(
            "t-6",
            "Drop the Windows build from 0.3",
            TaskStatus::Cancelled,
            Vec::new(),
            now - DAY,
        ),
    ];
    let mut tasks = tasks;
    tasks[4].notes = "Needs an Apple ID app password; asked the user.".into();
    AgentDetail {
        ledger: Ledger { tasks, next_id: 7 },
        inbox: vec![
            InboxItem {
                id: "q-1".into(),
                question: "t-5 is out of attempts: notarization needs an app-specific password for the release Apple ID. Ship 0.3 without notarizing the macOS build, or wait for you?".into(),
                options: vec![
                    "Ship without notarizing".into(),
                    "Wait for me".into(),
                ],
                task_id: None,
                created_at: ms(now - 20 * MIN),
                answered_at: None,
                answer: None,
                superseded: None,
            },
            InboxItem {
                id: "q-0".into(),
                question: "Include the Windows build in 0.3?".into(),
                options: vec!["Yes".into(), "No".into()],
                task_id: None,
                created_at: ms(now - DAY),
                answered_at: Some(ms(now - DAY + HOUR)),
                answer: Some("No".into()),
                superseded: None,
            },
        ],
        memory_files: vec![
            "MEMORY.md".into(),
            "directives.md".into(),
            "topics/release-process.md".into(),
            "topics/flaky-tests.md".into(),
        ],
    }
}

fn triage_detail(now: i64) -> AgentDetail {
    AgentDetail {
        ledger: Ledger {
            tasks: vec![task(
                "t-1",
                "Reproduce #812: hibernation drops the flush",
                TaskStatus::Running,
                vec![attempt(WORKER_TRIAGE, now - 10 * MIN, None, None)],
                now - HOUR,
            )],
            next_id: 2,
        },
        inbox: Vec::new(),
        memory_files: vec!["MEMORY.md".into(), "directives.md".into()],
    }
}

fn fresh_detail() -> AgentDetail {
    AgentDetail {
        ledger: Ledger::default(),
        inbox: Vec::new(),
        memory_files: vec!["MEMORY.md".into(), "directives.md".into()],
    }
}

fn memory(agent_id: &str, path: &str) -> Option<String> {
    let text = match (agent_id, path) {
        (RELEASE, "MEMORY.md") => {
            "# Release train\n\nShips Zeron releases: green CI, changelog, catalog, tags.\n\n\
             ## What I know\n\n- Release branches are `release/x.y`; tags are `vx.y.z`.\n\
             - `cargo test -p zeron-client` is the check for client work.\n\
             - The relay reconnect test flakes under load; see `topics/flaky-tests.md`.\n\n\
             ## Open threads\n\n1. **t-2** worker is on its second attempt.\n\
             2. **t-5** waits on the user (notarization).\n"
        }
        (RELEASE, "directives.md") => {
            "# Directives\n\n## 2026-10-23\n\nGet the 0.3 release out: green CI, the changelog, and the \
             model catalog bump. Ask before tagging.\n"
        }
        (RELEASE, "topics/release-process.md") => {
            "# Release process\n\n1. Cut `release/0.3` from `main`.\n2. Run the full suite.\n\
             3. Tag `v0.3.0` *after* the user says so.\n\n```sh\ngit switch -c release/0.3\n\
             git tag v0.3.0\n```\n"
        }
        (RELEASE, "topics/flaky-tests.md") => {
            "# Flaky tests\n\n| Test | Cause | Status |\n| --- | --- | --- |\n\
             | `reconnects_after_drop` | timer races the dial | fixing (t-2) |\n"
        }
        (_, "MEMORY.md") => "# Memory\n\nNothing yet.\n",
        (_, "directives.md") => "# Directives\n\nKeep the issue tracker tidy.\n",
        _ => return None,
    };
    Some(text.to_owned())
}

/// The demo host's Agent state, changed by answers and settings.
pub(crate) struct DemoAgents {
    details: Mutex<HashMap<String, AgentDetail>>,
    changed: watch::Sender<u64>,
}

impl DemoAgents {
    pub(crate) fn new() -> Self {
        let now = crate::now_ms();
        let details = HashMap::from([
            (RELEASE.to_owned(), release_detail(now)),
            (TRIAGE.to_owned(), triage_detail(now)),
            (DOCS.to_owned(), fresh_detail()),
        ]);
        Self {
            details: Mutex::new(details),
            changed: watch::channel(0).0,
        }
    }

    pub(crate) fn handles(method: &str) -> bool {
        matches!(
            method,
            m::AGENT_DETAIL
                | m::WATCH_AGENT_DETAIL
                | m::AGENT_ANSWER
                | m::AGENT_DIRECTIVE
                | m::READ_AGENT_MEMORY
                | m::UPDATE_AGENT
                | m::CREATE_AGENT
        )
    }

    fn detail(&self, agent_id: &str) -> Result<AgentDetail> {
        lock(&self.details)
            .get(agent_id)
            .cloned()
            .ok_or_else(|| ClientError::HostError(format!("no agent {agent_id}")))
    }

    fn bump(&self) {
        self.changed.send_modify(|n| *n += 1);
    }

    pub(crate) fn call(
        &self,
        client: &std::sync::Arc<ClientInner>,
        method: &str,
        params: &Value,
    ) -> Result<Value> {
        let agent_id = params["agentId"].as_str().unwrap_or_default();
        match method {
            m::AGENT_DETAIL => to_value(&self.detail(agent_id)?),
            m::READ_AGENT_MEMORY => {
                let path = params["path"].as_str().unwrap_or_default();
                let text = memory(agent_id, path)
                    .ok_or_else(|| ClientError::HostError(format!("no memory file {path}")))?;
                Ok(json!({ "path": path, "text": text }))
            }
            m::AGENT_ANSWER => {
                let item_id = params["itemId"].as_str().unwrap_or_default();
                let answer = params["answer"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                let (item, open) = {
                    let mut details = lock(&self.details);
                    let detail = details
                        .get_mut(agent_id)
                        .ok_or_else(|| ClientError::HostError(format!("no agent {agent_id}")))?;
                    let item = detail
                        .inbox
                        .iter_mut()
                        .find(|i| i.id == item_id && i.is_open())
                        .ok_or_else(|| {
                            ClientError::HostError("that question is closed".into())
                        })?;
                    item.answered_at = Some(Utc::now());
                    item.answer = Some(answer);
                    let item = item.clone();
                    (
                        item,
                        detail.inbox.iter().filter(|i| i.is_open()).count() as u32,
                    )
                };
                client.registry_write(|doc| {
                    doc.set_agent_open_questions(agent_id, open);
                    Ok(())
                })?;
                self.bump();
                to_value(&item)
            }
            m::AGENT_DIRECTIVE => {
                self.detail(agent_id)?;
                Ok(json!({}))
            }
            m::UPDATE_AGENT => {
                let patch: AgentPatch = serde_json::from_value(params["patch"].clone())
                    .map_err(|e| ClientError::InvalidArgument(e.to_string()))?;
                patch.validate().map_err(ClientError::HostError)?;
                // A state change archives or restores the coordinator chat
                // with the row (`RegistryDoc::update_agent`).
                let row = client.registry_write(|doc| {
                    doc.update_agent(agent_id, &patch)?;
                    Ok(doc.agent(agent_id))
                })?;
                to_value(
                    &row.ok_or_else(|| ClientError::HostError(format!("no agent {agent_id}")))?,
                )
            }
            m::CREATE_AGENT => {
                let row = self.create(client, params)?;
                to_value(&row)
            }
            other => Err(ClientError::Unsupported(other.to_owned())),
        }
    }

    /// What the host does for `CreateAgent`, minus the home folder: the
    /// coordinator chat, the row, and an empty ledger.
    fn create(&self, client: &std::sync::Arc<ClientInner>, params: &Value) -> Result<AgentRow> {
        let name = params["name"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_owned();
        zeron_proto::agents::validate_name(&name).map_err(ClientError::HostError)?;
        let coordinator: ChatConfig = serde_json::from_value(params["coordinator"].clone())
            .map_err(|e| ClientError::InvalidArgument(format!("coordinator: {e}")))?;
        let autonomy: Autonomy =
            serde_json::from_value(params["autonomy"].clone()).unwrap_or_default();
        let space_ids: Vec<String> =
            serde_json::from_value(params["spaceIds"].clone()).unwrap_or_default();
        let id = format!("agent-{}", crate::new_id());
        let chat_id = crate::new_id();
        let now = Utc::now();
        let device_id = client
            .workspace
            .state()
            .0
            .spaces
            .iter()
            .find(|s| space_ids.first() == Some(&s.id))
            .map_or_else(|| MAC.to_owned(), |s| s.device_id.clone());
        let chat = zeron_proto::Chat {
            id: chat_id.clone(),
            device_id: device_id.clone(),
            title: Some(name.clone()),
            archived: false,
            cwd: Some(format!("~/.zeron/agents/{id}")),
            branch: None,
            checkout_id: None,
            source_context: None,
            config: Some(coordinator.clone()),
            next_config: None,
            last_message_preview: None,
            last_message_author: None,
            last_message_at: Some(now),
            created_at: now,
            harness_session_id: None,
            harness_session_cwd: None,
            harness_session_harness: None,
            space_id: None,
            last_seen_at: Some(now),
            room_gen: Some(2),
            parent_chat_id: None,
            child_kind: None,
            sleep: None,
            ..Default::default()
        };
        let row = AgentRow {
            id: id.clone(),
            name,
            icon: params["icon"].as_str().map(str::to_owned),
            tint: params["tint"].as_str().map(str::to_owned),
            device_id,
            space_ids,
            chat_id,
            coordinator,
            worker_defaults: None,
            autonomy,
            limits: AgentLimits::default(),
            connectors: Vec::new(),
            state: AgentState::Active,
            open_questions: 0,
            home: chat.cwd.clone(),
            order_key: None,
            previous_chat_ids: Vec::new(),
            created_at: now,
        };
        client.registry_write(|doc| {
            doc.upsert_chat(&chat)?;
            doc.upsert_agent(&row)
        })?;
        lock(&self.details).insert(id, fresh_detail());
        Ok(row)
    }

    /// `WatchAgentDetail`: a frame now and one per change, until the receiver
    /// is dropped.
    pub(crate) fn watch(
        self: &std::sync::Arc<Self>,
        agent_id: &str,
    ) -> Result<mpsc::UnboundedReceiver<Value>> {
        self.detail(agent_id)?;
        let (tx, rx) = mpsc::unbounded_channel();
        let mut changes = self.changed.subscribe();
        let agents = std::sync::Arc::downgrade(self);
        let agent_id = agent_id.to_owned();
        crate::runtime::shared().spawn(async move {
            loop {
                let Some(frame) = agents
                    .upgrade()
                    .and_then(|a| a.detail(&agent_id).ok())
                    .and_then(|d| serde_json::to_value(d).ok())
                else {
                    return;
                };
                if tx.send(frame).is_err() {
                    return;
                }
                tokio::select! {
                    _ = tx.closed() => return,
                    changed = changes.changed() => if changed.is_err() { return },
                }
            }
        });
        Ok(rx)
    }
}

fn to_value<T: serde::Serialize>(value: &T) -> Result<Value> {
    serde_json::to_value(value).map_err(|e| ClientError::Internal(e.to_string()))
}

/// What a coordinator's transcript looks like after a day of work: the
/// directive, a pushed worker reply, and the question it asked.
pub(crate) fn release_transcript(host: &str, now: i64) -> Vec<zeron_doc::SessionMessageEntry> {
    use super::transcripts::{assistant, text, tool, user};
    let question = release_detail(now).inbox.remove(0);
    let asked = tool(
        "t1",
        zeron_proto::ToolCall::Mcp {
            server: "zeron".into(),
            tool: "ask_human".into(),
            input: Some(json!({ "question": question.question, "options": question.options })),
        },
        false,
        Some(&zeron_proto::agent_messages::asked_reply(&question.id)),
    );
    let reply = zeron_proto::chat_wait::reply_prompt(&FinishedChat {
        wait: ChatWait {
            chat_id: WORKER_CATALOG.into(),
            title: Some(CATALOG_TITLE.into()),
            baseline: None,
            never_ran: false,
        },
        end: TurnEnd::Completed,
        reply: Some(
            "## Report\n\nBumped `catalog/snapshot.json` to the 2026-10-25 models and \
             regenerated the fixtures. `cargo test -p zeron-client` passes (37 tests).\n\n\
             Nothing left; the PR is ready for review."
                .into(),
        ),
    });
    vec![
        user(
            "m1",
            now - 3 * HOUR,
            "Get the 0.3 release out: green CI, the changelog, and the model catalog bump. Ask before tagging.",
        ),
        assistant(
            "m2",
            host,
            now - 3 * HOUR + MIN,
            vec![text(
                "t0",
                "Planned six tasks. Started workers on **t-2** (the flaky relay test) and **t-4** \
                 (catalog bump); the changelog is done.",
            )],
        ),
        user("m3", now - 90 * MIN, &reply),
        assistant(
            "m4",
            host,
            now - 89 * MIN,
            vec![
                text(
                    "t0",
                    "t-4 passed its check; it waits for your review. t-5 (notarization) is out of \
                     attempts, so that one is yours to decide:",
                ),
                asked,
            ],
        ),
    ]
}

/// A worker's first message: the coordinator's brief, as routed.
pub(crate) fn worker_transcript(
    title: &str,
    host: &str,
    now: i64,
    reply: &str,
) -> Vec<zeron_doc::SessionMessageEntry> {
    use super::transcripts::{assistant, text, user};
    let label = zeron_proto::chat_wait::chat_label(Some("Release train"), RELEASE_CHAT);
    let brief = zeron_proto::chat_wait::routing_header(
        &label,
        RELEASE_CHAT,
        ReplyMode::Push,
        &format!("You are a worker for Release train, a Zeron Agent, on one task.\n\nTask {title}"),
    );
    vec![
        user("m1", now - 40 * MIN, &brief),
        assistant("m2", host, now - 39 * MIN, vec![text("t0", reply)]),
    ]
}
