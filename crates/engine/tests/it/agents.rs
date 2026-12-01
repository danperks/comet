//! Agents, end to end on a real engine with an echo harness: creation lays
//! out the home folder and starts the coordinator with a briefing the harness
//! sees but the transcript does not; the ledger, questions, checks and memory
//! files work through the RPCs the MCP tools and the UI use.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use zeron_doc::{
    MessagePart, MessageRole, MessageStatus, SessionCommandEntry, SessionCommandPayload,
    SessionCommandStatus, SessionMessageEntry,
};
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_harness::{Harness, HarnessError, RunControls};
use zeron_proto::{
    AgentEvent, DoneStatus, HarnessId, Model, ReasoningLevel, RunRequest, SteeringMode,
};
use zeron_rpc::methods;

/// Echoes each prompt, so the transcript shows what the harness was given.
struct EchoHarness;

#[async_trait]
impl Harness for EchoHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Mock
    }
    fn display_name(&self) -> &str {
        "Echo"
    }
    fn supports_steering(&self) -> bool {
        false
    }
    fn steering_mode(&self) -> SteeringMode {
        SteeringMode::TurnBoundary
    }
    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        &[ReasoningLevel::Medium]
    }
    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        Ok(vec![])
    }
    async fn run(
        &self,
        request: RunRequest,
        _controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        let events: Vec<Result<AgentEvent, HarnessError>> = vec![
            Ok(AgentEvent::SessionStarted {
                harness: HarnessId::Mock,
                model: "mock-1".into(),
                tools: vec![],
                cwd: request.cwd.clone(),
                session_id: "sess-agent".into(),
                assistant_message_id: format!("a-{}", request.prompt.len()),
            }),
            Ok(AgentEvent::TextDelta {
                text: format!("echo: {}", request.prompt),
            }),
            Ok(AgentEvent::Done {
                status: DoneStatus::Completed,
                result: None,
                error: None,
                session_id: Some("sess-agent".into()),
            }),
        ];
        Ok(futures::stream::iter(events).boxed())
    }
}

async fn wait_for<F: FnMut() -> bool>(mut predicate: F, what: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while !predicate() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn entries(core: &EngineCore, chat: &str) -> Vec<SessionMessageEntry> {
    core.doc_host
        .open(chat)
        .ok()
        .and_then(|h| h.doc().read_entries().ok())
        .unwrap_or_default()
}

fn texts(core: &EngineCore, chat: &str, role: MessageRole) -> Vec<String> {
    entries(core, chat)
        .iter()
        .filter(|e| e.role == role && e.status != Some(MessageStatus::Streaming))
        .map(|e| {
            e.parts
                .iter()
                .filter_map(|part| match part {
                    MessagePart::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("")
        })
        .collect()
}

async fn engine(dir: &std::path::Path) -> EngineCore {
    engine_with(dir, Arc::new(EchoHarness)).await
}

async fn engine_with(dir: &std::path::Path, harness: Arc<dyn Harness>) -> EngineCore {
    let registry = HarnessRegistry::new();
    registry.register(harness);
    let core = EngineCore::assemble(dir, Arc::new(registry), HarnessId::Mock, None)
        .expect("engine core assembles");
    // A run waits for the IPC port before it starts (startup grace). This
    // engine never serves IPC; publish a port so the coordinator turn runs.
    core.sessions.set_ipc_port(1);
    core
}

struct World {
    core: EngineCore,
    _tmp: tempfile::TempDir,
    repo: std::path::PathBuf,
}

async fn world() -> World {
    world_with(Arc::new(EchoHarness)).await
}

async fn world_with(harness: Arc<dyn Harness>) -> World {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = engine_with(&tmp.path().join("data"), harness).await;
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .status()
        .unwrap();
    let client = zeron_rpc::memory_client(core.rpc_service());
    client
        .call(
            methods::MUTATE,
            json!({
                "op": "createSpace",
                "spaceId": "space-1",
                "deviceId": core.device_id,
                "path": repo.to_string_lossy(),
                "gitDetected": true,
            }),
        )
        .await
        .expect("createSpace");
    World {
        core,
        _tmp: tmp,
        repo,
    }
}

async fn create_agent(core: &EngineCore, directive: Option<&str>) -> Value {
    let client = zeron_rpc::memory_client(core.rpc_service());
    client
        .call(
            methods::CREATE_AGENT,
            json!({
                "name": "Release Train",
                "spaceIds": ["space-1"],
                "coordinator": { "harness": "mock", "sandbox": "workspace-write" },
                "limits": { "width": 1, "attemptsPerTask": 2 },
                "directive": directive,
            }),
        )
        .await
        .expect("CreateAgent")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn creating_an_agent_starts_a_briefed_coordinator_in_its_home() {
    let w = world().await;
    let agent = create_agent(&w.core, Some("Ship the CSV parser fix.")).await;
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    let chat_id = agent["chatId"].as_str().unwrap().to_owned();
    let home = std::path::PathBuf::from(agent["home"].as_str().expect("home"));
    for file in [
        "AGENTS.md",
        "CLAUDE.md",
        "MEMORY.md",
        "directives.md",
        "ledger.json",
        "inbox.json",
    ] {
        assert!(home.join(file).is_file(), "{file}");
    }
    let instructions = std::fs::read_to_string(home.join("AGENTS.md")).unwrap();
    assert!(
        instructions.contains(&w.repo.to_string_lossy().to_string()),
        "scope named"
    );
    let chat = w
        .core
        .workspace
        .chat(&chat_id)
        .unwrap()
        .expect("coordinator chat");
    assert_eq!(chat.cwd.as_deref(), Some(home.to_string_lossy().as_ref()));
    assert_eq!(chat.title.as_deref(), Some("Release Train"));

    wait_for(
        || texts(&w.core, &chat_id, MessageRole::Assistant).len() == 1,
        "the coordinator's first turn",
    )
    .await;
    // The transcript shows what the user said; the harness got the briefing too.
    assert_eq!(
        texts(&w.core, &chat_id, MessageRole::User),
        vec!["Ship the CSV parser fix.".to_owned()]
    );
    // Delivered to the coordinator, it is on record as a directive, once.
    let directives = std::fs::read_to_string(home.join("directives.md")).unwrap();
    assert_eq!(directives.matches("Ship the CSV parser fix.").count(), 1, "{directives}");
    let echoed = texts(&w.core, &chat_id, MessageRole::Assistant).remove(0);
    assert!(
        echoed.starts_with("echo: [Zeron Agent briefing]"),
        "{echoed}"
    );
    assert!(echoed.contains("You are Release Train"), "{echoed}");
    assert!(echoed.contains("Ship the CSV parser fix."), "{echoed}");

    let client = zeron_rpc::memory_client(w.core.rpc_service());
    let listed = client.call(methods::LIST_AGENTS, json!({})).await.unwrap();
    assert_eq!(listed["agents"][0]["id"], agent_id.as_str());
    let found = client
        .call(methods::AGENT_FOR_CHAT, json!({ "chatId": chat_id }))
        .await
        .unwrap();
    assert_eq!(found["agent"]["id"], agent_id.as_str());
    let mut watch = client
        .subscribe(methods::WATCH_AGENTS, json!({}))
        .await
        .unwrap();
    let frame = watch.recv().await.expect("agents frame");
    assert_eq!(frame["agents"][0]["name"], "Release Train");
    w.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_ledger_questions_checks_and_memory_work_through_rpc() {
    let w = world().await;
    let agent = create_agent(&w.core, None).await;
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    let chat_id = agent["chatId"].as_str().unwrap().to_owned();
    let client = zeron_rpc::memory_client(w.core.rpc_service());
    let ledger = |op: Value| {
        client.call(
            methods::AGENT_LEDGER,
            json!({ "agentId": agent_id, "op": op }),
        )
    };

    for title in ["parser", "docs"] {
        ledger(json!({
            "op": "create",
            "title": title,
            "check": "test -f done.marker",
            "spaceId": "space-1",
        }))
        .await
        .expect("create task");
    }

    // A worker's checkout: a chat with its own folder.
    let checkout = w._tmp.path().join("wt-1");
    std::fs::create_dir_all(&checkout).unwrap();
    client
        .call(
            methods::MUTATE,
            json!({
                "op": "createChat", "chatId": "worker-1", "deviceId": w.core.device_id,
                "cwd": checkout.to_string_lossy(), "parentChatId": chat_id,
            }),
        )
        .await
        .expect("worker chat");
    ledger(json!({ "op": "startAttempt", "id": "t-1", "chatId": "worker-1" }))
        .await
        .expect("start t-1");
    let refused = ledger(json!({ "op": "startAttempt", "id": "t-2", "chatId": "worker-2" }))
        .await
        .expect_err("width 1");
    assert!(refused.to_string().contains("width"), "{refused}");

    let failed = client
        .call(
            methods::AGENT_VERIFY,
            json!({ "agentId": agent_id, "taskId": "t-1" }),
        )
        .await
        .expect("verify");
    assert_eq!(failed["passed"], false, "{failed}");
    std::fs::write(checkout.join("done.marker"), "").unwrap();
    let passed = client
        .call(
            methods::AGENT_VERIFY,
            json!({ "agentId": agent_id, "taskId": "t-1" }),
        )
        .await
        .expect("verify again");
    assert_eq!(passed["passed"], true, "{passed}");
    ledger(
        json!({ "op": "finishAttempt", "id": "t-1", "status": "done", "outcome": "check passes" }),
    )
    .await
    .expect("finish");

    let detail = client
        .call(methods::AGENT_DETAIL, json!({ "agentId": agent_id }))
        .await
        .unwrap();
    let t1 = &detail["ledger"]["tasks"][0];
    assert_eq!(t1["status"], "done");
    assert_eq!(t1["attempts"][0]["check"]["passed"], true);

    // A question, answered from the UI, reaches the coordinator as the user.
    let item = client
        .call(
            methods::AGENT_ASK,
            json!({ "agentId": agent_id, "question": "Merge t-1 into main?", "options": ["Yes", "No"] }),
        )
        .await
        .unwrap();
    let rows = client.call(methods::LIST_AGENTS, json!({})).await.unwrap();
    assert_eq!(
        rows["agents"][0]["openQuestions"], 1,
        "published for every device"
    );
    client
        .call(
            methods::AGENT_ANSWER,
            json!({ "agentId": agent_id, "itemId": item["id"], "answer": "Yes" }),
        )
        .await
        .unwrap();
    wait_for(
        || {
            texts(&w.core, &chat_id, MessageRole::User)
                .iter()
                .any(|t| t.contains("Answer to your question \"Merge t-1 into main?\": Yes"))
        },
        "the answer to reach the coordinator",
    )
    .await;
    let detail = client
        .call(methods::AGENT_DETAIL, json!({ "agentId": agent_id }))
        .await
        .unwrap();
    assert_eq!(detail["inbox"][0]["answer"], "Yes");
    let rows = client.call(methods::LIST_AGENTS, json!({})).await.unwrap();
    assert_eq!(rows["agents"][0]["openQuestions"], 0);

    // Memory files: readable, writable, and fenced into the home folder.
    client
        .call(
            methods::WRITE_AGENT_MEMORY,
            json!({ "agentId": agent_id, "path": "topics/build.md", "text": "cargo test -p x" }),
        )
        .await
        .unwrap();
    let read = client
        .call(
            methods::READ_AGENT_MEMORY,
            json!({ "agentId": agent_id, "path": "topics/build.md" }),
        )
        .await
        .unwrap();
    assert_eq!(read["text"], "cargo test -p x");
    assert!(
        client
            .call(
                methods::READ_AGENT_MEMORY,
                json!({ "agentId": agent_id, "path": "../../etc/hosts.md" })
            )
            .await
            .is_err()
    );
    let files = client
        .call(methods::AGENT_DETAIL, json!({ "agentId": agent_id }))
        .await
        .unwrap()["memoryFiles"]
        .clone();
    assert!(
        files
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "topics/build.md"),
        "{files}"
    );

    // Settings change from any device; archiving archives the coordinator.
    client
        .call(
            methods::UPDATE_AGENT,
            json!({ "agentId": agent_id, "patch": { "state": "archived" } }),
        )
        .await
        .unwrap();
    assert!(w.core.workspace.chat(&chat_id).unwrap().unwrap().archived);
    // Restoring the chat from the Archived list restores the Agent too.
    client
        .call(
            methods::MUTATE,
            json!({ "op": "setChatArchived", "chatId": chat_id, "archived": false }),
        )
        .await
        .unwrap();
    assert_eq!(
        w.core.workspace.agent(&agent_id).unwrap().state,
        zeron_proto::agents::AgentState::Active
    );
    w.core.shutdown().await;
}

/// Finishing a task archives its idle workers; a task waiting on review
/// keeps its worker open.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn finishing_a_task_archives_its_workers_and_review_keeps_them() {
    let w = world().await;
    let client = zeron_rpc::memory_client(w.core.rpc_service());
    let agent = client
        .call(
            methods::CREATE_AGENT,
            json!({
                "name": "Release Train",
                "spaceIds": ["space-1"],
                "coordinator": { "harness": "mock", "sandbox": "workspace-write" },
                "limits": { "width": 3, "attemptsPerTask": 2 },
            }),
        )
        .await
        .expect("CreateAgent");
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    let chat_id = agent["chatId"].as_str().unwrap().to_owned();
    let ledger = |op: Value| {
        client.call(
            methods::AGENT_LEDGER,
            json!({ "agentId": agent_id, "op": op }),
        )
    };
    for (task, worker) in [("t-1", "w-done"), ("t-2", "w-review"), ("t-3", "w-cancelled")] {
        ledger(json!({ "op": "create", "title": task, "spaceId": "space-1" }))
            .await
            .expect("create task");
        let checkout = w._tmp.path().join(worker);
        std::fs::create_dir_all(&checkout).unwrap();
        client
            .call(
                methods::MUTATE,
                json!({
                    "op": "createChat", "chatId": worker, "deviceId": w.core.device_id,
                    "cwd": checkout.to_string_lossy(), "parentChatId": chat_id,
                }),
            )
            .await
            .expect("worker chat");
        ledger(json!({ "op": "startAttempt", "id": task, "chatId": worker }))
            .await
            .expect("start");
    }
    ledger(json!({ "op": "finishAttempt", "id": "t-1", "status": "done" }))
        .await
        .expect("finish t-1");
    ledger(json!({ "op": "finishAttempt", "id": "t-2", "status": "review" }))
        .await
        .expect("t-2 to review");
    ledger(json!({ "op": "update", "id": "t-3", "status": "cancelled" }))
        .await
        .expect("cancel t-3");

    let archived = |id: &str| w.core.workspace.chat(id).unwrap().unwrap().archived;
    assert!(archived("w-done"));
    assert!(archived("w-cancelled"));
    assert!(!archived("w-review"));
    assert!(!archived(&chat_id), "the coordinator stays open");
    w.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refreshing_replaces_the_coordinator_and_keeps_its_home() {
    let w = world().await;
    let agent = create_agent(&w.core, Some("Ship the CSV parser fix.")).await;
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    let old_chat = agent["chatId"].as_str().unwrap().to_owned();
    let home = std::path::PathBuf::from(agent["home"].as_str().expect("home"));
    wait_for(
        || texts(&w.core, &old_chat, MessageRole::Assistant).len() == 1,
        "the first coordinator turn",
    )
    .await;
    std::fs::write(home.join("keep.txt"), "still here").unwrap();
    let kept = ["directives.md", "ledger.json", "MEMORY.md", "inbox.json", "AGENTS.md"]
        .into_iter()
        .map(|name| {
            (
                name,
                std::fs::read(home.join(name)).unwrap_or_else(|_| panic!("{name}")),
            )
        })
        .collect::<Vec<_>>();
    w.core
        .workspace
        .create_chat_with_parent(
            "worker-1",
            None,
            Some(w.core.device_id.as_str()),
            None,
            Some(w.repo.to_string_lossy().into_owned()),
            Some(old_chat.clone()),
        )
        .expect("worker chat");

    let client = zeron_rpc::memory_client(w.core.rpc_service());
    let refreshed = client
        .call(methods::REFRESH_AGENT, json!({ "agentId": agent_id }))
        .await
        .expect("RefreshAgent");
    let new_chat = refreshed["chatId"].as_str().unwrap().to_owned();
    assert_ne!(new_chat, old_chat);
    assert_eq!(refreshed["previousChatId"], old_chat.as_str());
    assert_eq!(refreshed["agent"]["chatId"], new_chat.as_str());
    assert_eq!(w.core.workspace.agent(&agent_id).unwrap().chat_id, new_chat);

    let old = w.core.workspace.chat(&old_chat).unwrap().unwrap();
    assert!(old.archived, "the previous coordinator leaves the sessions list");
    let new_row = w.core.workspace.chat(&new_chat).unwrap().unwrap();
    assert!(!new_row.archived);
    assert_eq!(new_row.title.as_deref(), Some("Release Train"));
    assert_eq!(new_row.cwd.as_deref(), Some(home.to_string_lossy().as_ref()));
    assert!(new_row.parent_chat_id.is_none());
    let worker = w.core.workspace.chat("worker-1").unwrap().unwrap();
    assert_eq!(worker.parent_chat_id.as_deref(), Some(new_chat.as_str()));

    for (name, bytes) in &kept {
        assert_eq!(
            &std::fs::read(home.join(name)).unwrap(),
            bytes,
            "{name} unchanged"
        );
    }
    assert_eq!(
        std::fs::read_to_string(home.join("keep.txt")).unwrap(),
        "still here"
    );

    wait_for(
        || texts(&w.core, &new_chat, MessageRole::Assistant).len() == 1,
        "the refreshed coordinator's turn",
    )
    .await;
    let user = texts(&w.core, &new_chat, MessageRole::User);
    assert!(
        user.iter()
            .any(|text| text.contains(&old_chat) && text.contains("was refreshed")),
        "{user:?}"
    );
    let echoed = texts(&w.core, &new_chat, MessageRole::Assistant).remove(0);
    assert!(echoed.contains(&old_chat), "{echoed}");
    assert!(echoed.contains("was refreshed"), "{echoed}");
    assert!(echoed.contains("Do not redo finished work."), "{echoed}");

    let gone = client
        .call(methods::AGENT_FOR_CHAT, json!({ "chatId": old_chat }))
        .await
        .unwrap();
    assert!(gone["agent"].is_null(), "{gone}");
    let found = client
        .call(methods::AGENT_FOR_CHAT, json!({ "chatId": new_chat }))
        .await
        .unwrap();
    assert_eq!(found["agent"]["id"], agent_id.as_str());
    w.core.shutdown().await;
}

/// Echoes each prompt, but holds the turn that answers a refresh note until
/// the test lets it go, and says when that turn has begun.
struct HeldHarness {
    begun: Arc<AtomicBool>,
    release: Arc<tokio::sync::Semaphore>,
}

#[async_trait]
impl Harness for HeldHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Mock
    }
    fn display_name(&self) -> &str {
        "Held"
    }
    fn supports_steering(&self) -> bool {
        false
    }
    fn steering_mode(&self) -> SteeringMode {
        SteeringMode::TurnBoundary
    }
    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        &[ReasoningLevel::Medium]
    }
    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        Ok(vec![])
    }
    async fn run(
        &self,
        request: RunRequest,
        _controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        let held = request.prompt.contains("was refreshed");
        let (begun, release) = (self.begun.clone(), self.release.clone());
        let started = futures::stream::iter(vec![Ok(AgentEvent::SessionStarted {
            harness: HarnessId::Mock,
            model: "mock-1".into(),
            tools: vec![],
            cwd: request.cwd.clone(),
            session_id: "sess-held".into(),
            assistant_message_id: format!("a-{}", request.prompt.len()),
        })]);
        let rest = futures::stream::once(async move {
            if held {
                begun.store(true, Ordering::SeqCst);
                let _ = release.acquire().await;
            }
            futures::stream::iter(vec![
                Ok(AgentEvent::TextDelta {
                    text: format!("echo: {}", request.prompt),
                }),
                Ok(AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result: None,
                    error: None,
                    session_id: Some("sess-held".into()),
                }),
            ])
        })
        .flatten();
        Ok(started.chain(rest).boxed())
    }
}

fn commands(core: &EngineCore, chat: &str) -> Vec<SessionCommandEntry> {
    core.doc_host
        .open(chat)
        .ok()
        .and_then(|h| h.doc().read_commands().ok())
        .unwrap_or_default()
}

/// A Stop that reaches the chat a refresh replaced ends nothing in the
/// Agent's new chat. Refresh sends one itself, to stop a wedged turn, and
/// the old chat can come to it after the Agent has moved on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_for_the_replaced_coordinator_leaves_the_new_one_running() {
    let begun = Arc::new(AtomicBool::new(false));
    let release = Arc::new(tokio::sync::Semaphore::new(0));
    let w = world_with(Arc::new(HeldHarness {
        begun: begun.clone(),
        release: release.clone(),
    }))
    .await;
    let agent = create_agent(&w.core, Some("Ship the CSV parser fix.")).await;
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    let old_chat = agent["chatId"].as_str().unwrap().to_owned();
    wait_for(
        || texts(&w.core, &old_chat, MessageRole::Assistant).len() == 1,
        "the first coordinator turn",
    )
    .await;
    let refreshed = zeron_rpc::memory_client(w.core.rpc_service())
        .call(methods::REFRESH_AGENT, json!({ "agentId": agent_id }))
        .await
        .expect("RefreshAgent");
    let new_chat = refreshed["chatId"].as_str().unwrap().to_owned();
    wait_for(
        || begun.load(Ordering::SeqCst),
        "the refreshed coordinator's turn to begin",
    )
    .await;

    // A Stop that lands in the old chat's doc once the Agent has moved on,
    // as one pressed on another device does.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    w.core
        .doc_host
        .open(&old_chat)
        .expect("the old chat")
        .doc()
        .queue_command(&SessionCommandEntry {
            id: "stop-late".into(),
            payload: SessionCommandPayload::Interrupt {},
            issued_by: w.core.device_id.to_string(),
            issued_at: now,
            based_on: None,
            expires_at: Some(now + 60_000),
            status: SessionCommandStatus::Pending,
            resolution: None,
        })
        .expect("the Stop is written");
    w.core.doc_host.kick_drains();
    wait_for(
        || {
            let settled = commands(&w.core, &old_chat);
            settled.iter().any(|c| c.id == "stop-late")
                && settled.iter().all(|c| c.status != SessionCommandStatus::Pending)
        },
        "the old chat to settle its Stops",
    )
    .await;
    let passed_on = commands(&w.core, &new_chat)
        .into_iter()
        .filter(|c| matches!(c.payload, SessionCommandPayload::Interrupt {}))
        .count();
    assert_eq!(passed_on, 0, "no Stop reaches the new coordinator");

    release.add_permits(1);
    wait_for(
        || {
            texts(&w.core, &new_chat, MessageRole::Assistant)
                .iter()
                .any(|text| text.starts_with("echo:") && text.contains("was refreshed"))
        },
        "the refreshed coordinator's turn",
    )
    .await;
    w.core.shutdown().await;
}

async fn ask(core: &EngineCore, agent_id: &str, question: &str, options: &[&str]) -> Result<Value, String> {
    zeron_rpc::memory_client(core.rpc_service())
        .call(
            methods::AGENT_ASK,
            json!({ "agentId": agent_id, "question": question, "options": options }),
        )
        .await
        .map_err(|e| e.to_string())
}

async fn open_questions(core: &EngineCore) -> u64 {
    let rows = zeron_rpc::memory_client(core.rpc_service())
        .call(methods::LIST_AGENTS, json!({}))
        .await
        .unwrap();
    rows["agents"][0]["openQuestions"].as_u64().unwrap()
}

async fn inbox(core: &EngineCore, agent_id: &str) -> Vec<Value> {
    zeron_rpc::memory_client(core.rpc_service())
        .call(methods::AGENT_DETAIL, json!({ "agentId": agent_id }))
        .await
        .unwrap()["inbox"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn run_prompt(prompt: &str, cwd: &std::path::Path) -> SessionCommandPayload {
    SessionCommandPayload::Run {
        request: zeron_proto::RunRequest {
            prompt: prompt.into(),
            harness: Some(HarnessId::Mock),
            model: None,
            reasoning: None,
            model_options: Default::default(),
            cwd: cwd.to_string_lossy().into_owned(),
            sandbox: zeron_proto::SandboxLevel::WorkspaceWrite,
            auto_approve: true,
            access: Default::default(),
            plan: false,
            code_mode: false,
            resume: None,
            attachments: Vec::new(),
            worktree: None,
            mcp: None,
            extra_mcp: Vec::new(),
            zeron_mcp_only: false,
            env: Default::default(),
        },
        message_id: format!("m-{prompt}"),
    }
}

fn steer(prompt: &str, typed: bool) -> SessionCommandPayload {
    SessionCommandPayload::Steer {
        prompt: prompt.into(),
        message_id: typed.then(|| format!("m-{}", prompt.len())),
        interrupt: false,
    }
}

/// `ask_human` is a choice: it needs options, and there is one open at a time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_question_needs_options_and_a_new_one_supersedes_the_last() {
    let w = world().await;
    let agent = create_agent(&w.core, None).await;
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    let client = zeron_rpc::memory_client(w.core.rpc_service());

    for options in [&[][..], &["Only one"], &["Same", " Same "], &["a", "b", "c", "d", "e"]] {
        let refused = ask(&w.core, &agent_id, "What next?", options).await.unwrap_err();
        assert!(refused.contains("normal message"), "{options:?}: {refused}");
    }
    assert_eq!(open_questions(&w.core).await, 0, "a refused question opens nothing");
    assert!(inbox(&w.core, &agent_id).await.is_empty());

    // A caller from before this change still sends taskId; it is ignored.
    let first = client
        .call(
            methods::AGENT_ASK,
            json!({ "agentId": agent_id, "question": "Merge t-1?", "options": ["Merge", "Wait"], "taskId": "t-1" }),
        )
        .await
        .unwrap();
    assert!(first.get("taskId").is_none(), "{first}");
    assert_eq!(open_questions(&w.core).await, 1);

    let second = ask(&w.core, &agent_id, "Rebase or merge?", &["Rebase", "Merge"]).await.unwrap();
    assert_eq!(open_questions(&w.core).await, 1, "one open at a time");
    let items = inbox(&w.core, &agent_id).await;
    assert_eq!(items[0]["superseded"], "question", "{items:?}");
    assert!(items[0]["answeredAt"].is_string(), "closed for older clients too");
    assert!(items[0].get("answer").is_none());
    assert!(items[1].get("answeredAt").is_none());

    let closed = client
        .call(
            methods::AGENT_ANSWER,
            json!({ "agentId": agent_id, "itemId": first["id"], "answer": "Merge" }),
        )
        .await
        .unwrap_err();
    assert!(closed.to_string().contains("moved past it"), "{closed}");
    client
        .call(
            methods::AGENT_ANSWER,
            json!({ "agentId": agent_id, "itemId": second["id"], "answer": "Rebase" }),
        )
        .await
        .unwrap();
    assert_eq!(open_questions(&w.core).await, 0);
    w.core.shutdown().await;
}

/// The user replying in the chat has moved past the prompt, so it closes
/// and the Agent stops reading "Needs you". What Zeron or another chat
/// writes there does not close it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_from_the_user_closes_the_open_question() {
    let w = world().await;
    let agent = create_agent(&w.core, Some("Ship the CSV parser fix.")).await;
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    let chat_id = agent["chatId"].as_str().unwrap().to_owned();
    wait_for(
        || texts(&w.core, &chat_id, MessageRole::Assistant).len() == 1,
        "the first coordinator turn",
    )
    .await;
    let item = ask(&w.core, &agent_id, "Merge t-1?", &["Merge", "Wait"]).await.unwrap();
    assert_eq!(open_questions(&w.core).await, 1);

    // A context note from Zeron, then a worker's message: neither is the user.
    let routed = zeron_proto::chat_wait::routing_header(
        "Worker (worker-1)",
        "worker-1",
        zeron_proto::chat_wait::ReplyMode::None,
        "t-1 passes its check",
    );
    for (prompt, typed) in [("[Zeron: your context is 80% full.] Save.", false), (routed.as_str(), true)] {
        w.core.doc_host.queue_command(&chat_id, steer(prompt, typed)).unwrap();
        let before = texts(&w.core, &chat_id, MessageRole::Assistant).len();
        wait_for(
            || texts(&w.core, &chat_id, MessageRole::Assistant).len() > before,
            "the coordinator's turn on a message that is not the user's",
        )
        .await;
        assert_eq!(open_questions(&w.core).await, 1, "{prompt}");
    }

    w.core
        .doc_host
        .queue_command(&chat_id, steer("Hold off, CI is red on main", true))
        .unwrap();
    let mut left = 0;
    for _ in 0..500 {
        left = open_questions(&w.core).await;
        if left == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(left, 0, "the user's message closes the question");
    let items = inbox(&w.core, &agent_id).await;
    assert_eq!(items[0]["superseded"], "message", "{items:?}");
    assert!(items[0]["answeredAt"].is_string());
    let late = zeron_rpc::memory_client(w.core.rpc_service())
        .call(
            methods::AGENT_ANSWER,
            json!({ "agentId": agent_id, "itemId": item["id"], "answer": "Merge" }),
        )
        .await
        .unwrap_err();
    assert!(late.to_string().contains("moved past it"), "{late}");
    w.core.shutdown().await;
}

/// A refreshed coordinator starts in an empty chat, which shows no prompt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refreshing_closes_the_open_question() {
    let w = world().await;
    let agent = create_agent(&w.core, None).await;
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    ask(&w.core, &agent_id, "Merge t-1?", &["Merge", "Wait"]).await.unwrap();
    zeron_rpc::memory_client(w.core.rpc_service())
        .call(methods::REFRESH_AGENT, json!({ "agentId": agent_id }))
        .await
        .expect("RefreshAgent");
    assert_eq!(open_questions(&w.core).await, 0);
    assert_eq!(inbox(&w.core, &agent_id).await[0]["superseded"], "refreshed");
    w.core.shutdown().await;
}

/// Refresh stops the old coordinator. A child's reply, a message still
/// addressed to the old id, and a sleep the old coordinator set all reach
/// the new one. The old chat stays archived and takes no further turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refreshing_archives_the_old_coordinator_and_reroutes_its_children() {
    let w = world().await;
    let agent = create_agent(&w.core, Some("Ship the CSV parser fix.")).await;
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    let old_chat = agent["chatId"].as_str().unwrap().to_owned();
    wait_for(
        || texts(&w.core, &old_chat, MessageRole::Assistant).len() == 1,
        "the first coordinator turn",
    )
    .await;
    let old_turns = texts(&w.core, &old_chat, MessageRole::Assistant).len();
    w.core
        .workspace
        .create_chat_with_parent(
            "worker-1",
            None,
            Some(w.core.device_id.as_str()),
            None,
            Some(w.repo.to_string_lossy().into_owned()),
            Some(old_chat.clone()),
        )
        .expect("worker chat");

    let client = zeron_rpc::memory_client(w.core.rpc_service());
    client
        .call(
            methods::EXPECT_REPLY,
            json!({
                "chatId": old_chat,
                "from": { "chatId": "worker-1", "title": "Worker", "neverRan": true },
            }),
        )
        .await
        .expect("ExpectReply");
    client
        .call(
            methods::SLEEP,
            json!({
                "chatId": old_chat,
                "durationMs": 3_600_000,
                "wakePrompt": "wake-from-old",
            }),
        )
        .await
        .expect("Sleep");

    let refreshed = client
        .call(methods::REFRESH_AGENT, json!({ "agentId": agent_id }))
        .await
        .expect("RefreshAgent");
    let new_chat = refreshed["chatId"].as_str().unwrap().to_owned();
    assert!(w.core.workspace.chat(&old_chat).unwrap().unwrap().archived);

    let sleeps = client.call(methods::LIST_SLEEPS, json!({})).await.unwrap();
    let owed_to: Vec<_> = sleeps["sleeps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["chatId"] == new_chat)
        .collect();
    assert_eq!(owed_to.len(), 1, "the old sleep moved: {sleeps}");
    assert!(
        sleeps["sleeps"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["chatId"] != old_chat),
        "{sleeps}"
    );
    client
        .call(methods::WAKE_NOW, json!({ "chatId": new_chat }))
        .await
        .unwrap();
    wait_for(
        || {
            texts(&w.core, &new_chat, MessageRole::User)
                .iter()
                .any(|text| text.contains("wake-from-old"))
        },
        "the carried sleep wakes the new coordinator",
    )
    .await;

    w.core
        .doc_host
        .queue_command("worker-1", run_prompt("child-finished", &w.repo))
        .unwrap();
    wait_for(
        || {
            texts(&w.core, &new_chat, MessageRole::User)
                .iter()
                .any(|text| text.contains("child-finished") || text.contains("Worker"))
        },
        "the child's reply on the new coordinator",
    )
    .await;

    w.core
        .doc_host
        .queue_command(&old_chat, run_prompt("ping-old-coordinator", &w.repo))
        .unwrap();
    wait_for(
        || {
            texts(&w.core, &new_chat, MessageRole::User)
                .iter()
                .any(|text| text.contains("ping-old-coordinator"))
        },
        "a message addressed to the old id",
    )
    .await;
    assert!(
        w.core.workspace.chat(&old_chat).unwrap().unwrap().archived,
        "messaging the old coordinator does not revive it"
    );
    assert_eq!(
        texts(&w.core, &old_chat, MessageRole::Assistant).len(),
        old_turns,
        "the old coordinator takes no new turn"
    );

    assert_eq!(
        texts(&w.core, &old_chat, MessageRole::Assistant).len(),
        old_turns
    );
    w.core.shutdown().await;
}

/// The retired-coordinator map is part of the agent row, so a new engine
/// built from the same data dir still forwards to the current chat.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_replaced_coordinator_stays_retired_after_restart() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let data = tmp.path().join("data");
    let core = engine(&data).await;
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .status()
        .unwrap();
    let client = zeron_rpc::memory_client(core.rpc_service());
    client
        .call(
            methods::MUTATE,
            json!({
                "op": "createSpace",
                "spaceId": "space-1",
                "deviceId": core.device_id,
                "path": repo.to_string_lossy(),
                "gitDetected": true,
            }),
        )
        .await
        .unwrap();
    let agent = create_agent(&core, None).await;
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    let old_chat = agent["chatId"].as_str().unwrap().to_owned();
    let refreshed = client
        .call(methods::REFRESH_AGENT, json!({ "agentId": agent_id }))
        .await
        .unwrap();
    let new_chat = refreshed["chatId"].as_str().unwrap().to_owned();
    assert!(
        core.workspace
            .agent(&agent_id)
            .unwrap()
            .previous_chat_ids
            .contains(&old_chat)
    );
    core.shutdown().await;
    drop(core);

    let core = engine(&data).await;
    assert!(core.workspace.chat(&old_chat).unwrap().unwrap().archived);
    core.doc_host
        .queue_command(&old_chat, run_prompt("after-restart", &repo))
        .unwrap();
    wait_for(
        || {
            texts(&core, &new_chat, MessageRole::User)
                .iter()
                .any(|text| text.contains("after-restart"))
        },
        "the restarted engine forwards to the current coordinator",
    )
    .await;
    assert!(core.workspace.chat(&old_chat).unwrap().unwrap().archived);
    assert!(
        texts(&core, &old_chat, MessageRole::User)
            .iter()
            .all(|text| !text.contains("after-restart"))
    );
    core.shutdown().await;
}

/// Questions left open by an engine from before prompts were a choice in
/// the chat: the next start closes the ones nothing can answer, and the
/// Agent stops reading "Needs you".
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn starting_the_engine_closes_questions_the_chat_cannot_answer() {
    let World { core, _tmp: tmp, .. } = world().await;
    let data = tmp.path().join("data");
    let agent = create_agent(&core, Some("Ship the CSV parser fix.")).await;
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    let chat_id = agent["chatId"].as_str().unwrap().to_owned();
    let home = std::path::PathBuf::from(agent["home"].as_str().expect("home"));
    wait_for(
        || texts(&core, &chat_id, MessageRole::Assistant).len() == 1,
        "the first coordinator turn",
    )
    .await;
    // What an older engine left: an open-ended question, a choice asked in
    // a chat this coordinator no longer has, and one already answered.
    std::fs::write(
        home.join("inbox.json"),
        serde_json::to_vec_pretty(&json!([
            { "id": "q-open-ended", "question": "What should the release be called?",
              "taskId": "t-1", "createdAt": "2026-11-01T10:00:00Z" },
            { "id": "q-answered", "question": "Merge t-1?", "options": ["Yes", "No"],
              "createdAt": "2026-11-01T11:00:00Z", "answeredAt": "2026-11-01T11:05:00Z", "answer": "Yes" },
            { "id": "q-lost", "question": "Rebase or merge?", "options": ["Rebase", "Merge"],
              "createdAt": "2026-11-01T12:00:00Z" },
        ]))
        .unwrap(),
    )
    .unwrap();
    core.workspace.set_agent_open_questions(&agent_id, 2);
    assert_eq!(open_questions(&core).await, 2);
    core.shutdown().await;
    drop(core);

    let core = engine(&data).await;
    let mut left = u64::MAX;
    for _ in 0..500 {
        left = open_questions(&core).await;
        if left == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(left, 0, "the stuck Agent clears");
    let items = inbox(&core, &agent_id).await;
    assert_eq!(items[0]["superseded"], "notAChoice", "{items:?}");
    assert!(items[0]["answeredAt"].is_string());
    assert_eq!(items[1]["answer"], "Yes", "an answered question is left alone");
    assert!(items[1].get("superseded").is_none());
    assert_eq!(items[1]["answeredAt"], "2026-11-01T11:05:00Z");
    assert_eq!(items[2]["superseded"], "refreshed", "{items:?}");
    let journal: String = std::fs::read_dir(home.join("journal"))
        .unwrap()
        .filter_map(|entry| std::fs::read_to_string(entry.ok()?.path()).ok())
        .collect();
    assert!(journal.contains("Closed an unanswered question"), "{journal}");
    core.shutdown().await;
}

/// A call as an agent's `zeron mcp` server makes it: through the allow-list
/// of the agent-scoped token, as `Caller::Agent` for `chat`.
async fn as_agent(
    core: &EngineCore,
    chat: Option<&str>,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    use zeron_rpc::RpcService as _;
    assert!(
        zeron_rpc::agent_allowed(method),
        "{method} is not open to the agent-scoped token"
    );
    let caller = zeron_rpc::Caller::Agent {
        chat: chat.map(str::to_owned),
    };
    let rpc = core.rpc_service();
    match zeron_rpc::with_caller(caller, rpc.handle(method, params)).await {
        Ok(zeron_rpc::RpcReply::Value(value)) => Ok(value),
        Ok(zeron_rpc::RpcReply::Stream(_)) => panic!("{method} streamed"),
        Err(err) => Err(err.to_string()),
    }
}

/// The regression: upstream scoped the MCP server's IPC token to an
/// allow-list that named none of the Agent RPCs, so a coordinator's server
/// could not learn it was one and its Agent tools were gone. A coordinator
/// reaches every RPC its tools use, for its own Agent; no other chat does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_coordinators_mcp_server_reaches_its_own_agent_and_no_other_chat_does() {
    let w = world().await;
    let agent = create_agent(&w.core, None).await;
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    let coordinator = agent["chatId"].as_str().unwrap().to_owned();
    let local = zeron_rpc::memory_client(w.core.rpc_service());
    let checkout = w._tmp.path().join("wt-1");
    std::fs::create_dir_all(&checkout).unwrap();
    for (chat, cwd) in [("outsider", &w.repo), ("worker-1", &checkout)] {
        local
            .call(
                methods::MUTATE,
                json!({
                    "op": "createChat", "chatId": chat, "deviceId": w.core.device_id,
                    "cwd": cwd.to_string_lossy(),
                }),
            )
            .await
            .expect("chat");
    }

    // The probes the server makes at start: is this chat a coordinator, the
    // tool policy, and whether the chat may use the desktop.
    let own = as_agent(
        &w.core,
        Some(&coordinator),
        methods::AGENT_FOR_CHAT,
        json!({ "chatId": coordinator }),
    )
    .await
    .expect("AgentForChat");
    assert_eq!(own["agent"]["id"], agent_id.as_str(), "{own}");
    as_agent(&w.core, Some(&coordinator), methods::GET_AGENT_TOOL_POLICY, json!({}))
        .await
        .expect("GetAgentToolPolicy");
    let status = as_agent(
        &w.core,
        Some(&coordinator),
        methods::COMPUTER_USE_STATUS,
        json!({ "chatId": coordinator }),
    )
    .await
    .expect("ComputerUseStatus");
    assert_eq!(status["approved"], false, "{status}");

    // task_create, start_worker's attempt, verify_task, task_list, ask_human.
    let ledger = |chat: &'static str, op: Value| {
        let chat = if chat == "coordinator" { coordinator.clone() } else { chat.to_owned() };
        let params = json!({ "agentId": agent_id, "op": op });
        let core = &w.core;
        async move { as_agent(core, Some(&chat), methods::AGENT_LEDGER, params).await }
    };
    ledger(
        "coordinator",
        json!({ "op": "create", "title": "parser", "check": "true", "spaceId": "space-1" }),
    )
    .await
    .expect("task_create");
    ledger(
        "coordinator",
        json!({ "op": "startAttempt", "id": "t-1", "chatId": "worker-1" }),
    )
    .await
    .expect("start_worker's attempt");
    let task = json!({ "agentId": agent_id, "taskId": "t-1" });
    let checked = as_agent(&w.core, Some(&coordinator), methods::AGENT_VERIFY, task.clone())
        .await
        .expect("verify_task");
    assert_eq!(checked["passed"], true, "{checked}");
    let ask = json!({ "agentId": agent_id, "question": "Ship it?", "options": ["Yes", "No"] });
    as_agent(&w.core, Some(&coordinator), methods::AGENT_ASK, ask.clone())
        .await
        .expect("ask_human");
    let named = json!({ "agentId": agent_id });
    let detail = as_agent(&w.core, Some(&coordinator), methods::AGENT_DETAIL, named.clone())
        .await
        .expect("task_list");
    assert_eq!(detail["ledger"]["tasks"].as_array().unwrap().len(), 1, "{detail}");
    assert_eq!(open_questions(&w.core).await, 1);

    // Another chat is no one's coordinator, whatever chat or Agent it names.
    let other = as_agent(
        &w.core,
        Some("outsider"),
        methods::AGENT_FOR_CHAT,
        json!({ "chatId": coordinator }),
    )
    .await
    .expect("AgentForChat");
    assert!(other["agent"].is_null(), "{other}");
    let cancel = json!({ "op": "update", "id": "t-1", "status": "cancelled" });
    assert!(ledger("outsider", cancel).await.is_err());
    for chat in [Some("outsider"), Some("worker-1"), None] {
        for (method, params) in [
            (methods::AGENT_DETAIL, named.clone()),
            (methods::AGENT_VERIFY, task.clone()),
            (methods::AGENT_ASK, ask.clone()),
        ] {
            let refused = as_agent(&w.core, chat, method, params)
                .await
                .expect_err("only the coordinator");
            assert!(refused.contains("coordinator"), "{method} {chat:?}: {refused}");
        }
    }
    // Nor does the coordinator reach an Agent that isn't its own.
    let foreign = as_agent(
        &w.core,
        Some(&coordinator),
        methods::AGENT_DETAIL,
        json!({ "agentId": "not-mine" }),
    )
    .await
    .expect_err("its own Agent only");
    assert!(foreign.contains("coordinator"), "{foreign}");
    let detail = local.call(methods::AGENT_DETAIL, named).await.unwrap();
    assert_eq!(detail["ledger"]["tasks"][0]["status"], "running", "{detail}");
    assert_eq!(open_questions(&w.core).await, 1, "no one asked in its name");
    w.core.shutdown().await;
}

/// Answers each run with the Zeron tools that run was given: it lists them
/// from the engine's MCP endpoint with the run's own token, as an agent's
/// MCP client does when it starts.
struct ListingHarness;

#[async_trait]
impl Harness for ListingHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Mock
    }
    fn display_name(&self) -> &str {
        "Listing"
    }
    fn supports_steering(&self) -> bool {
        false
    }
    fn steering_mode(&self) -> SteeringMode {
        SteeringMode::TurnBoundary
    }
    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        &[ReasoningLevel::Medium]
    }
    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        Ok(vec![])
    }
    async fn run(
        &self,
        request: RunRequest,
        _controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        let http = request
            .mcp
            .as_ref()
            .and_then(|mcp| mcp.http.clone())
            .expect("the engine serves this run's Zeron tools");
        let token = http.bearer_token().expect("a bearer token").to_owned();
        let tools = served_tools(&http.url, &token).await;
        let events: Vec<Result<AgentEvent, HarnessError>> = vec![
            Ok(AgentEvent::SessionStarted {
                harness: HarnessId::Mock,
                model: "mock-1".into(),
                tools: vec![],
                cwd: request.cwd.clone(),
                session_id: "sess-listing".into(),
                assistant_message_id: format!("a-{}", request.prompt.len()),
            }),
            Ok(AgentEvent::TextDelta {
                text: format!("tools: {}", tools.join(" ")),
            }),
            Ok(AgentEvent::Done {
                status: DoneStatus::Completed,
                result: None,
                error: None,
                session_id: Some("sess-listing".into()),
            }),
        ];
        Ok(futures::stream::iter(events).boxed())
    }
}

/// `tools/list` over one raw HTTP/1.1 POST to the engine's MCP endpoint.
async fn served_tools(url: &str, token: &str) -> Vec<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (authority, path) = url
        .strip_prefix("http://")
        .and_then(|rest| rest.split_once('/'))
        .expect("an http url");
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }).to_string();
    let mut stream = tokio::net::TcpStream::connect(authority).await.unwrap();
    let request = format!(
        "POST /{path} HTTP/1.1\r\nHost: {authority}\r\nAuthorization: Bearer {token}\r\n\
         Accept: application/json, text/event-stream\r\nContent-Type: application/json\r\n\
         Connection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).await.unwrap();
    let reply: Value = raw
        .find('{')
        .zip(raw.rfind('}'))
        .and_then(|(from, to)| serde_json::from_str(&raw[from..=to]).ok())
        .unwrap_or_else(|| panic!("a JSON-RPC reply: {raw}"));
    reply["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("a tool list: {reply}"))
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect()
}

const COORDINATOR_TOOLS: [&str; 8] = [
    "agent_status",
    "task_create",
    "task_update",
    "task_list",
    "start_worker",
    "verify_task",
    "finish_task",
    "ask_human",
];

fn coordinator_tools_in(reply: &str) -> Vec<&'static str> {
    let names: Vec<&str> = reply.split_whitespace().collect();
    COORDINATOR_TOOLS
        .into_iter()
        .filter(|tool| names.contains(tool))
        .collect()
}

/// The run of an Agent's coordinator is given the coordinator tools by the
/// engine's own MCP endpoint, which is where every run's Zeron tools come
/// from; any other chat's run is not. They went missing for every
/// coordinator when the endpoint arrived, because only a `zeron mcp`
/// process asked which Agent its chat coordinates.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_coordinator_s_run_is_served_the_coordinator_tools() {
    let w = world_with(Arc::new(ListingHarness)).await;
    w.core
        .sessions
        .serve_mcp_endpoint(w.core.rpc_service())
        .await
        .expect("the MCP endpoint");
    let agent = create_agent(&w.core, Some("Ship the CSV parser fix.")).await;
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    let chat_id = agent["chatId"].as_str().unwrap().to_owned();
    wait_for(
        || texts(&w.core, &chat_id, MessageRole::Assistant).len() == 1,
        "the coordinator's first turn",
    )
    .await;
    let listed = texts(&w.core, &chat_id, MessageRole::Assistant).remove(0);
    assert_eq!(coordinator_tools_in(&listed), COORDINATOR_TOOLS, "{listed}");

    // A chat that coordinates nothing, in the same engine.
    w.core
        .workspace
        .create_chat_with_parent(
            "plain-1",
            None,
            Some(w.core.device_id.as_str()),
            None,
            Some(w.repo.to_string_lossy().into_owned()),
            None,
        )
        .expect("an ordinary chat");
    w.core
        .doc_host
        .queue_command("plain-1", run_prompt("hello", &w.repo))
        .unwrap();
    wait_for(
        || texts(&w.core, "plain-1", MessageRole::Assistant).len() == 1,
        "the ordinary chat's turn",
    )
    .await;
    let listed = texts(&w.core, "plain-1", MessageRole::Assistant).remove(0);
    assert!(listed.split_whitespace().any(|name| name == "whoami"), "{listed}");
    assert!(coordinator_tools_in(&listed).is_empty(), "{listed}");

    // Refresh hands the Agent to a new chat: its run gets the tools, and
    // the chat it replaced is told why it has none.
    let client = zeron_rpc::memory_client(w.core.rpc_service());
    let refreshed = client
        .call(methods::REFRESH_AGENT, json!({ "agentId": agent_id }))
        .await
        .expect("RefreshAgent");
    let new_chat = refreshed["chatId"].as_str().unwrap().to_owned();
    wait_for(
        || texts(&w.core, &new_chat, MessageRole::Assistant).len() == 1,
        "the refreshed coordinator's turn",
    )
    .await;
    let listed = texts(&w.core, &new_chat, MessageRole::Assistant).remove(0);
    assert_eq!(coordinator_tools_in(&listed), COORDINATOR_TOOLS, "{listed}");
    let replaced = client
        .call(methods::AGENT_FOR_CHAT, json!({ "chatId": chat_id }))
        .await
        .unwrap();
    assert!(replaced["agent"].is_null(), "{replaced}");
    let reason = replaced["reason"].as_str().expect("a reason");
    assert!(reason.contains("was refreshed"), "{reason}");
    assert!(reason.contains(&new_chat), "{reason}");
    let plain = client
        .call(methods::AGENT_FOR_CHAT, json!({ "chatId": "plain-1" }))
        .await
        .unwrap();
    assert_eq!(plain, json!({ "agent": null }), "an ordinary chat needs no reason");
    // So is a top-level chat in the Agent's home that no row names.
    w.core
        .workspace
        .create_chat_with_parent(
            "stray-1",
            None,
            Some(w.core.device_id.as_str()),
            None,
            Some(agent["home"].as_str().expect("home").to_owned()),
            None,
        )
        .expect("a chat in the Agent's home");
    let stray = client
        .call(methods::AGENT_FOR_CHAT, json!({ "chatId": "stray-1" }))
        .await
        .unwrap();
    assert!(stray["agent"].is_null(), "{stray}");
    let reason = stray["reason"].as_str().expect("a reason");
    assert!(reason.contains("home folder of Agent"), "{reason}");
    assert!(reason.contains(&agent_id) && reason.contains(&new_chat), "{reason}");
    w.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reordering_agents_via_rpc_updates_list_watch_and_persists() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let data = tmp.path().join("data");
    let core = engine(&data).await;
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&repo)
        .status()
        .unwrap();
    let client = zeron_rpc::memory_client(core.rpc_service());
    client
        .call(
            methods::MUTATE,
            json!({
                "op": "createSpace",
                "spaceId": "space-1",
                "deviceId": core.device_id,
                "path": repo.to_string_lossy(),
                "gitDetected": true,
            }),
        )
        .await
        .unwrap();

    let mut created = Vec::new();
    for name in ["Alpha", "Beta", "Gamma"] {
        let a = client
            .call(
                methods::CREATE_AGENT,
                json!({
                    "name": name,
                    "spaceIds": ["space-1"],
                    "coordinator": { "harness": "mock", "sandbox": "workspace-write" },
                }),
            )
            .await
            .expect("CreateAgent");
        created.push(a["id"].as_str().unwrap().to_owned());
    }
    let [a, b, c] = [created[0].clone(), created[1].clone(), created[2].clone()];

    let ids_from = |val: &Value| -> Vec<String> {
        val["agents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_owned())
            .collect()
    };

    let initial = client.call(methods::LIST_AGENTS, json!({})).await.unwrap();
    assert_eq!(ids_from(&initial), vec![a.clone(), b.clone(), c.clone()]);

    let mut watch = client
        .subscribe(methods::WATCH_AGENTS, json!({}))
        .await
        .unwrap();
    let first_frame = watch.recv().await.expect("initial watch frame");
    assert_eq!(ids_from(&first_frame), vec![a.clone(), b.clone(), c.clone()]);

    let desired = vec![c.clone(), a.clone(), b.clone()];
    let reordered = client
        .call(methods::REORDER_AGENTS, json!({ "agentIds": desired }))
        .await
        .expect("ReorderAgents");
    assert_eq!(ids_from(&reordered), desired);

    let listed = client.call(methods::LIST_AGENTS, json!({})).await.unwrap();
    assert_eq!(ids_from(&listed), desired);

    let next_frame = tokio::time::timeout(Duration::from_secs(5), watch.recv())
        .await
        .expect("watch update timely")
        .expect("watch update frame");
    assert_eq!(ids_from(&next_frame), desired);

    core.shutdown().await;
    drop(core);

    // Persists across engine restart.
    let core = engine(&data).await;
    let client = zeron_rpc::memory_client(core.rpc_service());
    let after_restart = client.call(methods::LIST_AGENTS, json!({})).await.unwrap();
    assert_eq!(ids_from(&after_restart), desired);
    core.shutdown().await;
}
