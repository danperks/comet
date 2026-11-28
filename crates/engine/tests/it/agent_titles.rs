//! Agents that name their own sessions (ACP `session_info_update`): their
//! title wins, a generated one follows only when the turn ends without it,
//! and a person's rename always stands.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::json;
use zeron_engine::registry::title_frequency::methods;
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_harness::mock::MockHarness;
use zeron_harness::{Harness, HarnessError, RunControls};
use zeron_proto::{
    AgentEvent, DoneStatus, HarnessId, Model, ReasoningLevel, RunRequest, SandboxLevel,
    SteeringMode,
};

/// Each run names its session when its queued script says so; title runs
/// answer with numbered titles so a generated one is observable.
struct SelfNaming {
    titles_by_run: Mutex<VecDeque<Option<&'static str>>>,
    generated: AtomicUsize,
}

#[async_trait::async_trait]
impl Harness for SelfNaming {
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
    fn emits_titles(&self, _request: &RunRequest) -> bool {
        true
    }
    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        Ok(Vec::new())
    }
    async fn run_title(
        &self,
        _request: RunRequest,
        _controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        let n = self.generated.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(futures::stream::iter([
            Ok(AgentEvent::TextDelta {
                text: format!("Generated {n}"),
            }),
            Ok(done()),
        ])
        .boxed())
    }
    async fn run(
        &self,
        request: RunRequest,
        controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        let title = self.titles_by_run.lock().unwrap().pop_front().flatten();
        let mut script = Vec::new();
        if let Some(title) = title {
            script.push(AgentEvent::TitleChanged {
                title: title.into(),
            });
        }
        script.push(AgentEvent::TextDelta {
            text: "done".into(),
        });
        script.push(done());
        MockHarness { script }.run(request, controls).await
    }
}

fn done() -> AgentEvent {
    AgentEvent::Done {
        status: DoneStatus::Completed,
        result: None,
        error: None,
        session_id: None,
    }
}

struct Fixture {
    _tmp: tempfile::TempDir,
    core: EngineCore,
    harness: Arc<SelfNaming>,
    cwd: String,
}

fn fixture(titles_by_run: &[Option<&'static str>]) -> Fixture {
    let tmp = tempfile::tempdir().expect("tempdir");
    let data = tmp.path().join("data");
    std::fs::create_dir_all(&data).expect("data dir");
    let harness = Arc::new(SelfNaming {
        titles_by_run: Mutex::new(titles_by_run.iter().copied().collect()),
        generated: AtomicUsize::new(0),
    });
    let registry = HarnessRegistry::new();
    registry.register(harness.clone());
    let core = EngineCore::assemble(&data, Arc::new(registry), HarnessId::Mock, None)
        .expect("engine assembles");
    let cwd = tmp.path().join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let cwd = cwd.to_string_lossy().into_owned();
    Fixture {
        _tmp: tmp,
        core,
        harness,
        cwd,
    }
}

impl Fixture {
    fn create_chat(&self, chat_id: &str) {
        let space = format!("space-{chat_id}");
        self.core
            .workspace
            .create_space(&space, &self.core.device_id, &self.cwd, None, true)
            .expect("create space");
        self.core
            .workspace
            .create_chat(chat_id, Some(&space), None, None, Some(self.cwd.clone()))
            .expect("create chat");
    }

    async fn run_turn(&self, chat_id: &str, prompt: &str) {
        let request = RunRequest {
            env: Default::default(),
            prompt: prompt.into(),
            harness: None,
            model: None,
            reasoning: None,
            model_options: serde_json::Map::new(),
            cwd: self.cwd.clone(),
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
        self.core
            .sessions
            .dispatch(chat_id, HarnessId::Mock, request, None)
            .await
            .expect("dispatch");
        wait_for("turn to finish", || {
            (!self.core.sessions.any_active()).then_some(())
        })
        .await;
    }

    fn title(&self, chat_id: &str) -> Option<String> {
        self.core.workspace.chat(chat_id).ok().flatten()?.title
    }

    fn generated(&self) -> usize {
        self.harness.generated.load(Ordering::SeqCst)
    }
}

async fn wait_for<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    // Well inside the 20s wait for an agent title: a generated title that
    // only came after it ran out fails here.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agents_title_names_the_chat_without_a_generated_one() {
    let f = fixture(&[Some("Agent Named This"), None]);
    f.create_chat("chat-agent");
    f.run_turn("chat-agent", "first request").await;
    assert_eq!(f.title("chat-agent").as_deref(), Some("Agent Named This"));
    // Detached titling would have finished well within this.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(f.generated(), 0);
    assert_eq!(f.title("chat-agent").as_deref(), Some("Agent Named This"));

    f.run_turn("chat-agent", "second request").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(f.generated(), 0, "new chats only: named once");
    assert_eq!(f.title("chat-agent").as_deref(), Some("Agent Named This"));
    f.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_ending_without_the_agents_title_generates_one() {
    let f = fixture(&[None]);
    f.create_chat("chat-silent");
    f.run_turn("chat-silent", "first request").await;
    let title = wait_for("generated title", || f.title("chat-silent")).await;
    assert_eq!(title, "Generated 1");
    assert_eq!(f.generated(), 1);
    f.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agents_title_never_replaces_a_person_rename() {
    let f = fixture(&[Some("Agent Named This")]);
    f.create_chat("chat-mine");
    f.core
        .workspace
        .rename_chat("chat-mine", "My Name")
        .expect("rename");
    f.run_turn("chat-mine", "first request").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(f.title("chat-mine").as_deref(), Some("My Name"));
    assert_eq!(f.generated(), 0);
    f.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_turn_retitles_after_the_agents_title() {
    let f = fixture(&[Some("Agent Named This"), None]);
    let client = zeron_rpc::memory_client(f.core.rpc_service());
    client
        .call(
            methods::SET_TITLE_FREQUENCY,
            json!({ "frequency": "everyTurn" }),
        )
        .await
        .expect("set frequency");
    f.create_chat("chat-every");
    f.run_turn("chat-every", "first request").await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(f.title("chat-every").as_deref(), Some("Agent Named This"));
    assert_eq!(f.generated(), 0, "the agent's title is this turn's title");

    f.run_turn("chat-every", "second request").await;
    let title = wait_for("re-title", || {
        f.title("chat-every").filter(|t| t != "Agent Named This")
    })
    .await;
    assert_eq!(title, "Generated 1");
    f.core.shutdown().await;
}
