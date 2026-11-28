//! Re-title frequency end to end: a chat named automatically is named again
//! after completed turns when the device asks for it, and a person's rename
//! stops that for good.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::json;
use zeron_engine::registry::title_frequency::{TitleFrequency, methods};
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_harness::mock::MockHarness;
use zeron_harness::{Harness, HarnessError, RunControls};
use zeron_proto::{
    AgentEvent, DoneStatus, HarnessId, Model, ReasoningLevel, RunRequest, SandboxLevel,
    SteeringMode,
};

/// The mock, except each title run answers with the next numbered title, so
/// a re-title is observable.
struct NumberedTitles {
    mock: MockHarness,
    titles: AtomicUsize,
}

#[async_trait::async_trait]
impl Harness for NumberedTitles {
    fn id(&self) -> HarnessId {
        HarnessId::Mock
    }
    fn display_name(&self) -> &str {
        "Mock"
    }
    fn supports_steering(&self) -> bool {
        false
    }
    fn steering_mode(&self) -> SteeringMode {
        SteeringMode::TurnBoundary
    }
    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        &[]
    }
    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        Ok(Vec::new())
    }
    async fn run_title(
        &self,
        _request: RunRequest,
        _controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        let n = self.titles.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(futures::stream::iter([
            Ok(AgentEvent::TextDelta {
                text: format!("Title {n}"),
            }),
            Ok(AgentEvent::Done {
                status: DoneStatus::Completed,
                result: None,
                error: None,
                session_id: None,
            }),
        ])
        .boxed())
    }
    async fn run(
        &self,
        request: RunRequest,
        controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        self.mock.run(request, controls).await
    }
}

fn assemble(dir: &std::path::Path) -> EngineCore {
    std::fs::create_dir_all(dir).expect("data dir");
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(NumberedTitles {
        mock: MockHarness {
            script: vec![
                AgentEvent::TextDelta {
                    text: "done".into(),
                },
                AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result: None,
                    error: None,
                    session_id: None,
                },
            ],
        },
        titles: AtomicUsize::new(0),
    }));
    EngineCore::assemble(dir, Arc::new(registry), HarnessId::Mock, None).expect("engine assembles")
}

async fn run_turn(core: &EngineCore, chat_id: &str, cwd: &str, prompt: &str) {
    let request = RunRequest {
        env: Default::default(),
        prompt: prompt.into(),
        harness: None,
        model: None,
        reasoning: None,
        model_options: serde_json::Map::new(),
        cwd: cwd.into(),
        sandbox: SandboxLevel::ReadOnly,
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
    };
    core.sessions
        .dispatch(chat_id, HarnessId::Mock, request, None)
        .await
        .expect("dispatch");
    wait_for("turn to finish", || {
        (!core.sessions.any_active()).then_some(())
    })
    .await;
    // Titling runs detached after the turn.
    tokio::time::sleep(Duration::from_millis(300)).await;
}

async fn wait_for<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn title(core: &EngineCore, chat_id: &str) -> Option<String> {
    core.workspace.chat(chat_id).ok().flatten()?.title
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_turn_retitles_until_a_person_renames() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let cwd = tmp.path().join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let cwd = cwd.to_string_lossy().into_owned();
    let client = zeron_rpc::memory_client(core.rpc_service());
    let reply = client
        .call(
            methods::SET_TITLE_FREQUENCY,
            json!({ "frequency": "everyTurn" }),
        )
        .await
        .expect("set frequency");
    assert_eq!(reply["frequency"], "everyTurn");
    assert_eq!(core.registry.title_frequency(), TitleFrequency::EveryTurn);

    let chat_id = "chat-retitle";
    core.workspace
        .create_space("space-retitle", &core.device_id, &cwd, None, true)
        .expect("create space");
    core.workspace
        .create_chat(
            chat_id,
            Some("space-retitle"),
            None,
            None,
            Some(cwd.clone()),
        )
        .expect("create chat");

    run_turn(&core, chat_id, &cwd, "first request").await;
    let first = title(&core, chat_id).expect("titled");
    assert!(first.starts_with("Title "), "{first}");

    run_turn(&core, chat_id, &cwd, "second request").await;
    let second = title(&core, chat_id).expect("titled");
    assert_ne!(second, first, "every turn re-titles");

    core.workspace
        .rename_chat(chat_id, "My Name")
        .expect("rename");
    run_turn(&core, chat_id, &cwd, "third request").await;
    assert_eq!(title(&core, chat_id).as_deref(), Some("My Name"));
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_chats_only_names_once() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let cwd = tmp.path().join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let cwd = cwd.to_string_lossy().into_owned();

    let chat_id = "chat-once";
    core.workspace
        .create_space("space-once", &core.device_id, &cwd, None, true)
        .expect("create space");
    core.workspace
        .create_chat(chat_id, Some("space-once"), None, None, Some(cwd.clone()))
        .expect("create chat");

    run_turn(&core, chat_id, &cwd, "first request").await;
    let first = title(&core, chat_id).expect("titled");
    run_turn(&core, chat_id, &cwd, "second request").await;
    assert_eq!(title(&core, chat_id), Some(first));
    core.shutdown().await;
}
