//! The engine mirrors a mode the agent switched to on its own onto the chat.
//!
//! When a run reports `AgentEvent::ModeChanged` (ACP `current_mode_update`),
//! the engine writes it into the chat config's `model_options["mode"]`, so the
//! composer's Mode chip stops lying when the agent left plan mode by itself,
//! and so the next run re-asserts it.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;

use zeron_doc::{MessageRole, MessageStatus, SessionCommandPayload, SessionMessageEntry};
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_harness::{Harness, HarnessError, RunControls};
use zeron_proto::{
    AgentEvent, ChatConfig, DoneStatus, HarnessId, Model, ReasoningLevel, RunRequest, SandboxLevel,
    SteeringMode,
};

const CHAT: &str = "chat-mode-mirror";

/// Emits one scripted `ModeChanged` per run: pops the front of `modes` and,
/// unless it is `None`, reports that mode after `SessionStarted`.
struct ModeHarness {
    modes: Arc<Mutex<VecDeque<Option<String>>>>,
}

#[async_trait]
impl Harness for ModeHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Mock
    }
    fn display_name(&self) -> &str {
        "Mode"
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
        let mode = self.modes.lock().expect("mode queue").pop_front().flatten();
        let mut events: Vec<Result<AgentEvent, HarnessError>> =
            vec![Ok(AgentEvent::SessionStarted {
                harness: HarnessId::Mock,
                model: "mock-1".into(),
                tools: vec![],
                cwd: request.cwd.clone(),
                session_id: "hs-mode-1".into(),
                assistant_message_id: "a-1".into(),
            })];
        if let Some(mode) = mode {
            events.push(Ok(AgentEvent::ModeChanged { mode }));
        }
        events.push(Ok(AgentEvent::TextDelta { text: "ack".into() }));
        events.push(Ok(AgentEvent::Done {
            status: DoneStatus::Completed,
            result: None,
            error: None,
            session_id: Some("hs-mode-1".into()),
        }));
        Ok(futures::stream::iter(events).boxed())
    }
}

fn assemble(dir: &std::path::Path, modes: Arc<Mutex<VecDeque<Option<String>>>>) -> EngineCore {
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(ModeHarness { modes }));
    EngineCore::assemble(dir, Arc::new(registry), HarnessId::Mock, None)
        .expect("engine core assembles")
}

/// Create + pre-title the chat with an explicit config (no mode picked), so
/// the auto-titler never fires an extra harness run that would eat a mode.
fn pre_title(core: &EngineCore) {
    core.workspace
        .create_space("space-mode", &core.device_id, "/tmp", None, false)
        .expect("create space row");
    let config = ChatConfig {
        harness: HarnessId::Mock,
        model: Some("mock-1".into()),
        reasoning: None,
        model_options: Default::default(),
        sandbox: SandboxLevel::WorkspaceWrite,
        access: Default::default(),
        plan: false,
    };
    core.workspace
        .create_chat(
            CHAT,
            Some("space-mode"),
            None,
            Some(config),
            Some("/tmp".into()),
        )
        .expect("create chat row");
    core.workspace
        .rename_chat(CHAT, "Pre-titled")
        .expect("rename chat");
}

fn queue_run(core: &EngineCore, message_id: &str) {
    core.doc_host
        .queue_command(
            CHAT,
            SessionCommandPayload::Run {
                request: RunRequest {
                    env: Default::default(),
                    prompt: "go".into(),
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
            },
        )
        .expect("queue run command");
}

fn entries_now(core: &EngineCore) -> Vec<SessionMessageEntry> {
    core.doc_host
        .open(CHAT)
        .ok()
        .and_then(|h| h.doc().read_entries().ok())
        .unwrap_or_default()
}

fn complete_assistant_count(core: &EngineCore) -> usize {
    entries_now(core)
        .iter()
        .filter(|e| e.role == MessageRole::Assistant && e.status == Some(MessageStatus::Complete))
        .count()
}

fn stored_mode(core: &EngineCore) -> Option<String> {
    core.workspace
        .chat_config(CHAT)?
        .model_options
        .get("mode")
        .and_then(|v| v.as_str())
        .map(str::to_owned)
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

async fn turn(core: &EngineCore, n: usize) {
    queue_run(core, &format!("msg-{n}"));
    wait_for(|| complete_assistant_count(core) == n, "turn to complete").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn mode_changed_is_mirrored_onto_the_chat_row() {
    let tmp = tempfile::tempdir().unwrap();
    let modes = Arc::new(Mutex::new(VecDeque::from([
        Some("bypassPermissions".to_string()),
        Some("plan".to_string()),
        Some("default".to_string()),
        Some("default".to_string()),
        None,
    ])));
    let core = assemble(&tmp.path().join("data"), modes);
    pre_title(&core);
    assert_eq!(stored_mode(&core), None, "no mode on a fresh row");

    // The driver's own no-prompts pick, confirmed by the agent, is not a
    // choice to pin: the chip stays on its default.
    turn(&core, 1).await;
    assert_eq!(stored_mode(&core), None, "an auto mode is not pinned");

    turn(&core, 2).await;
    assert_eq!(
        stored_mode(&core).as_deref(),
        Some("plan"),
        "the agent entering plan mode is mirrored onto the chat row"
    );

    turn(&core, 3).await;
    assert_eq!(
        stored_mode(&core).as_deref(),
        Some("default"),
        "leaving plan mode mid-run is mirrored, not just the first report"
    );

    turn(&core, 4).await;
    assert_eq!(
        stored_mode(&core).as_deref(),
        Some("default"),
        "a repeat is a no-op"
    );

    // A turn that reports nothing leaves the mirrored mode alone.
    turn(&core, 5).await;
    assert_eq!(stored_mode(&core).as_deref(), Some("default"));

    core.shutdown().await;
}
