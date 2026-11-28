//! Archiving a chat stops it. The host cancels the live turn the way Cancel
//! does, leaving the queue frozen, and drops a pending sleep. Nothing restarts
//! the chat while it stays archived: not its queue, not a sleep's wake, and
//! not boot recovery.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;

use serde_json::json;
use zeron_doc::{
    MessagePart, MessageRole, MessageStatus, SessionCommandPayload, SessionCommandStatus,
    SessionDoc, SessionMessageEntry,
};
use zeron_engine::{EngineCore, HarnessRegistry, RunJournal};
use zeron_harness::{Harness, HarnessError, RunControls};
use zeron_proto::{
    AgentEvent, DoneStatus, HarnessId, Model, ReasoningLevel, RunRequest, SandboxLevel,
    SteeringMode,
};
use zeron_rpc::methods;
use zeron_sync::DocsStore;

const CHAT: &str = "chat-archive-stop";

/// Records each prompt it is handed, then works until interrupted. Turn-boundary
/// steering keeps messages sent mid-turn in the queue.
struct HangingHarness {
    prompts: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl Harness for HangingHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Mock
    }
    fn display_name(&self) -> &str {
        "Hanging"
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
        controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        self.prompts
            .lock()
            .expect("prompt log")
            .push(request.prompt.clone());
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<AgentEvent, HarnessError>>(8);
        let token = controls.interrupt.clone();
        tokio::spawn(async move {
            let _ = tx
                .send(Ok(AgentEvent::SessionStarted {
                    harness: HarnessId::Mock,
                    model: "mock-1".into(),
                    tools: vec![],
                    cwd: request.cwd.clone(),
                    session_id: "hs-archive".into(),
                    assistant_message_id: format!("a-{}", request.prompt.len()),
                }))
                .await;
            let _ = tx
                .send(Ok(AgentEvent::TextDelta {
                    text: "working".into(),
                }))
                .await;
            token.cancelled().await;
            let _ = tx
                .send(Ok(AgentEvent::Done {
                    status: DoneStatus::Interrupted,
                    result: None,
                    error: None,
                    session_id: Some("hs-archive".into()),
                }))
                .await;
        });
        Ok(futures::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|event| (event, rx))
        })
        .boxed())
    }
}

fn assemble(dir: &std::path::Path) -> (EngineCore, Arc<Mutex<Vec<String>>>) {
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(HangingHarness {
        prompts: prompts.clone(),
    }));
    let core = EngineCore::assemble(dir, Arc::new(registry), HarnessId::Mock, None)
        .expect("engine core assembles");
    (core, prompts)
}

async fn mutate(core: &EngineCore, params: serde_json::Value) {
    zeron_rpc::memory_client(core.rpc_service())
        .call(methods::MUTATE, params)
        .await
        .expect("mutate");
}

/// Pre-titled so the auto-titler never dispatches a harness request of its own.
async fn create_chat(core: &EngineCore) {
    mutate(
        core,
        json!({ "op": "createChat", "chatId": CHAT, "deviceId": core.device_id }),
    )
    .await;
    core.workspace
        .rename_chat(CHAT, "Pre-titled")
        .expect("rename chat");
}

/// The sidebar's archive: the same mutate ⌘W sends.
async fn archive(core: &EngineCore) {
    mutate(
        core,
        json!({ "op": "setChatArchived", "chatId": CHAT, "archived": true }),
    )
    .await;
}

fn run(prompt: &str, message_id: &str) -> SessionCommandPayload {
    SessionCommandPayload::Run {
        request: RunRequest {
            env: Default::default(),
            prompt: prompt.into(),
            harness: None,
            model: None,
            reasoning: None,
            model_options: Default::default(),
            cwd: "/tmp".into(),
            sandbox: SandboxLevel::WorkspaceWrite,
            auto_approve: true,
            attachments: Vec::new(),
            worktree: None,
            resume: None,
            mcp: None,
            access: Default::default(),
            extra_mcp: Vec::new(),
            zeron_mcp_only: false,
            plan: false,
            code_mode: false,
        },
        message_id: message_id.into(),
    }
}

fn archived(core: &EngineCore) -> bool {
    core.workspace
        .chat(CHAT)
        .ok()
        .flatten()
        .is_some_and(|chat| chat.archived)
}

fn queue_texts(core: &EngineCore) -> Vec<String> {
    core.doc_host
        .open(CHAT)
        .ok()
        .and_then(|h| h.doc().read_queue().ok())
        .unwrap_or_default()
        .into_iter()
        .map(|item| item.text)
        .collect()
}

fn command_status(core: &EngineCore, id: &str) -> Option<(SessionCommandStatus, Option<String>)> {
    core.doc_host
        .open(CHAT)
        .ok()?
        .doc()
        .read_commands()
        .ok()?
        .into_iter()
        .find(|c| c.id == id)
        .map(|c| (c.status, c.resolution))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

async fn wait_for<F>(mut predicate: F, what: &str)
where
    F: FnMut() -> bool,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !predicate() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archiving_a_running_chat_stops_it_and_keeps_it_stopped() {
    let tmp = tempfile::tempdir().unwrap();
    let (core, prompts) = assemble(&tmp.path().join("data"));
    create_chat(&core).await;

    core.doc_host
        .queue_command(CHAT, run("start something long", "m-1"))
        .expect("queue run");
    wait_for(
        || core.sessions.turn_in_flight(CHAT),
        "the turn to go in flight",
    )
    .await;
    core.doc_host
        .queue_message(CHAT, "queued behind it", Vec::new())
        .expect("queue a follow-up");
    wait_for(
        || queue_texts(&core) == ["queued behind it"],
        "the follow-up to be queued",
    )
    .await;

    archive(&core).await;
    wait_for(
        || !core.sessions.turn_in_flight(CHAT),
        "the archived chat's turn to stop",
    )
    .await;

    // A wake already on its way finds the chat archived: rejected, and the
    // chat stays archived.
    let wake = core
        .doc_host
        .queue_command(
            CHAT,
            SessionCommandPayload::Steer {
                prompt: "wake up".into(),
                message_id: None,
                interrupt: false,
            },
        )
        .expect("queue a wake");
    wait_for(
        || {
            command_status(&core, &wake)
                == Some((
                    SessionCommandStatus::Rejected,
                    Some("chat is archived".into()),
                ))
        },
        "the wake to be rejected",
    )
    .await;

    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        prompts.lock().unwrap().clone(),
        vec!["start something long"],
        "nothing starts another turn in an archived chat"
    );
    assert_eq!(queue_texts(&core), vec!["queued behind it"]);
    assert!(archived(&core), "a wake does not unarchive the chat");
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn archiving_a_sleeping_chat_cancels_its_wake() {
    let tmp = tempfile::tempdir().unwrap();
    let (core, _prompts) = assemble(&tmp.path().join("data"));
    create_chat(&core).await;

    let client = zeron_rpc::memory_client(core.rpc_service());
    client
        .call(
            methods::SLEEP,
            json!({ "chatId": CHAT, "durationMs": 3_600_000, "reason": "check back later" }),
        )
        .await
        .expect("Sleep");
    let pending = || async {
        client
            .call(methods::LIST_SLEEPS, json!({}))
            .await
            .expect("ListSleeps")["sleeps"]
            .as_array()
            .expect("sleeps")
            .len()
    };
    assert_eq!(pending().await, 1, "precondition: asleep");

    archive(&core).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while pending().await > 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for the archive to cancel the sleep"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    core.shutdown().await;
}

/// A turn cut off by a crash moments ago would normally be revived on boot.
/// Not in a chat that was archived.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn boot_recovery_leaves_an_archived_chat_stopped() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("data");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("device-id"), "dev-crash").unwrap();
    {
        let (core, _prompts) = assemble(&dir);
        create_chat(&core).await;
        archive(&core).await;
        core.shutdown().await;
    }

    let now = now_ms();
    {
        let store = DocsStore::open(dir.join("orgs/dev-org/dev-user")).unwrap();
        let doc = SessionDoc::init(CHAT).unwrap();
        for (id, role, text, ago, status) in [
            (
                "msg-user-1",
                MessageRole::User,
                "long task",
                60_000,
                MessageStatus::Complete,
            ),
            (
                "msg-assistant-1",
                MessageRole::Assistant,
                "partial…",
                30_000,
                MessageStatus::Streaming,
            ),
        ] {
            doc.push_message(&SessionMessageEntry {
                id: id.into(),
                role,
                parts: vec![MessagePart::Text {
                    id: "t0".into(),
                    text: text.into(),
                }],
                created_at: now - ago,
                device_id: "dev-crash".into(),
                status: Some(status),
                continuation_of: None,
                duration_ms: None,
            })
            .unwrap();
        }
        store
            .save_snapshot(CHAT, &doc.export_snapshot().unwrap())
            .unwrap();
        let journal = RunJournal::open(dir.join("orgs/dev-org/dev-user/journals")).unwrap();
        journal
            .append(
                CHAT,
                &AgentEvent::SessionStarted {
                    harness: HarnessId::Mock,
                    model: "mock-1".into(),
                    tools: vec![],
                    cwd: "/tmp".into(),
                    session_id: "hs-crash".into(),
                    assistant_message_id: "msg-assistant-1".into(),
                },
            )
            .unwrap();
    }

    let (core, prompts) = assemble(&dir);
    let entries = |core: &EngineCore| {
        core.doc_host
            .open(CHAT)
            .ok()
            .and_then(|h| h.doc().read_entries().ok())
            .unwrap_or_default()
    };
    wait_for(
        || {
            entries(&core)
                .iter()
                .any(|e| e.status == Some(MessageStatus::Aborted))
        },
        "boot recovery to settle the crashed entry",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        prompts.lock().unwrap().is_empty(),
        "boot recovery must not revive a chat that was archived"
    );
    core.shutdown().await;
}
