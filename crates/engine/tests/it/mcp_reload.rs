//! Settings → MCP changes reach a chat's agent on its next prompt.
//!
//! An ACP agent reads its MCP servers only when its session starts, and drops
//! for good any server that fails there. A persistent session parked between
//! turns therefore keeps the set it loaded with — including a hole where a
//! server was down at the time — through every steered turn after it. After a
//! Settings change (an edit, a toggle, a Refresh that reaches the server) the
//! next prompt replaces that child with a `session/load` of the same
//! conversation; a turn that is still working is never cut off for it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use tokio::sync::Notify;

use zeron_doc::{MessagePart, MessageRole, MessageStatus, SessionMessageEntry};
use zeron_engine::{EngineCore, HarnessRegistry, SteerOutcome};
use zeron_harness::{Harness, HarnessError, RunControls};
use zeron_proto::mcp::{McpConnectionKind, McpSecretPatch, McpServerPublic};
use zeron_proto::{
    AgentEvent, DoneStatus, HarnessId, Model, ReasoningLevel, RunRequest, SandboxLevel,
    SessionStatus, SteeringMode,
};

const CHAT: &str = "chat-mcp-reload";
const SESSION: &str = "hs-mcp-reload";
/// An ACP harness: only those are handed the user's servers.
const HARNESS: HarnessId = HarnessId::Grok;

/// What one `run()` was handed: the session it was asked to resume, and the
/// names of the user servers the engine scoped it with.
#[derive(Clone, Debug)]
struct Started {
    resume: Option<String>,
    servers: Vec<String>,
}

/// Holds the first child's first turn in a chosen state until notified.
#[derive(Default)]
struct Gates {
    /// Before the turn's `Done`: the turn stays working.
    done: Option<Arc<Notify>>,
    /// After that `Done`, before the mailbox is read: the session sits
    /// parked with a steered prompt that has not started yet.
    mailbox: Option<Arc<Notify>>,
}

/// The persistent-session shape: the stream stays open after each `Done` and
/// serves follow-ups from the mailbox, so every entry in `runs` is a child.
struct ServingHarness {
    runs: Arc<Mutex<Vec<Started>>>,
    gates: Mutex<Option<Gates>>,
}

#[async_trait]
impl Harness for ServingHarness {
    fn id(&self) -> HarnessId {
        HARNESS
    }
    fn display_name(&self) -> &str {
        "Serving"
    }
    fn supports_steering(&self) -> bool {
        true
    }
    fn steering_mode(&self) -> SteeringMode {
        SteeringMode::StepBoundary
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
        self.runs.lock().unwrap().push(Started {
            resume: request.resume.clone(),
            // Read inside the engine's scope, as the ACP driver does when it
            // builds `session/new`.
            servers: zeron_harness::mcp_client::scoped_user_servers()
                .iter()
                .filter_map(|s| s.get("name").and_then(|n| n.as_str()).map(str::to_string))
                .collect(),
        });
        let gates = self.gates.lock().unwrap().take().unwrap_or_default();
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<AgentEvent, HarnessError>>(32);
        let mut steering = controls.steering;
        let interrupt = controls.interrupt;
        tokio::spawn(async move {
            let done = || AgentEvent::Done {
                status: DoneStatus::Completed,
                result: None,
                error: None,
                session_id: Some(SESSION.into()),
            };
            let serve = async {
                let opening = [
                    AgentEvent::SessionStarted {
                        harness: HARNESS,
                        model: "mock-1".into(),
                        tools: vec![],
                        cwd: request.cwd.clone(),
                        session_id: SESSION.into(),
                        assistant_message_id: "a-1".into(),
                    },
                    AgentEvent::TextDelta {
                        text: format!("ack: {}", request.prompt),
                    },
                ];
                for ev in opening {
                    if tx.send(Ok(ev)).await.is_err() {
                        return;
                    }
                }
                if let Some(gate) = &gates.done {
                    gate.notified().await;
                }
                if tx.send(Ok(done())).await.is_err() {
                    return;
                }
                if let Some(gate) = &gates.mailbox {
                    gate.notified().await;
                }
                while let Some(steer) = steering.recv().await {
                    let turn = [
                        AgentEvent::Steered {
                            assistant_message_id: None,
                            next_assistant_message_id: steer.message_id.map(|id| format!("a-{id}")),
                        },
                        AgentEvent::TextDelta {
                            text: format!("ack: {}", steer.prompt),
                        },
                        done(),
                    ];
                    for ev in turn {
                        if tx.send(Ok(ev)).await.is_err() {
                            return;
                        }
                    }
                }
            };
            // An interrupt ends the stream, the way an agent child exits.
            tokio::select! {
                _ = interrupt.cancelled() => {}
                _ = serve => {}
            }
        });
        Ok(futures::stream::unfold(
            rx,
            |mut rx| async move { rx.recv().await.map(|ev| (ev, rx)) },
        )
        .boxed())
    }
}

struct Fixture {
    core: EngineCore,
    runs: Arc<Mutex<Vec<Started>>>,
    cwd: String,
    _tmp: tempfile::TempDir,
}

fn fixture(gates: Gates) -> Fixture {
    let tmp = tempfile::tempdir().expect("tempdir");
    let runs = Arc::new(Mutex::new(Vec::new()));
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(ServingHarness {
        runs: runs.clone(),
        gates: Mutex::new(Some(gates)),
    }));
    let data = tmp.path().join("data");
    std::fs::create_dir_all(&data).expect("data dir");
    let core = EngineCore::assemble(&data, Arc::new(registry), HARNESS, None)
        .expect("engine assembles");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    let cwd = std::fs::canonicalize(&work)
        .expect("canonical cwd")
        .display()
        .to_string();
    // Titled up front so the auto-titler never sends this harness a request.
    core.workspace
        .create_space("space-mcp-reload", &core.device_id, &cwd, None, false)
        .expect("create space");
    core.workspace
        .create_chat(CHAT, Some("space-mcp-reload"), None, None, None)
        .expect("create chat");
    core.workspace
        .rename_chat(CHAT, "Pre-titled")
        .expect("rename chat");
    Fixture {
        core,
        runs,
        cwd,
        _tmp: tmp,
    }
}

impl Fixture {
    async fn send(&self, prompt: &str, message_id: &str) -> String {
        self.core
            .sessions
            .dispatch(
                CHAT,
                HARNESS,
                RunRequest {
                    env: Default::default(),
                    mcp: None,
                    prompt: prompt.into(),
                    harness: None,
                    model: None,
                    reasoning: None,
                    model_options: Default::default(),
                    cwd: self.cwd.clone(),
                    sandbox: SandboxLevel::WorkspaceWrite,
                    auto_approve: true,
                    attachments: Vec::new(),
                    worktree: None,
                    resume: None,
                    access: Default::default(),
                    extra_mcp: Vec::new(),
                    plan: false,
                    code_mode: false,
                },
                Some(message_id.into()),
            )
            .await
            .expect("dispatch")
    }

    fn started(&self) -> Vec<Started> {
        self.runs.lock().unwrap().clone()
    }

    fn entries(&self) -> Vec<SessionMessageEntry> {
        self.core
            .doc_host
            .open(CHAT)
            .ok()
            .and_then(|h| h.doc().read_entries().ok())
            .unwrap_or_default()
    }

    fn completed(&self) -> usize {
        self.entries()
            .iter()
            .filter(|e| {
                e.role == MessageRole::Assistant && e.status == Some(MessageStatus::Complete)
            })
            .count()
    }

    fn status(&self) -> Option<SessionStatus> {
        self.core.sessions.session_status(CHAT).map(|s| s.status)
    }

    /// Wait until `turns` answers are complete and the session is parked.
    async fn settled(&self, turns: usize) {
        wait_for(
            || self.completed() == turns && self.status() == Some(SessionStatus::Idle),
            &format!("{turns} turns to settle"),
        )
        .await;
    }

    fn aborted(&self) -> usize {
        self.entries()
            .iter()
            .filter(|e| e.status == Some(MessageStatus::Aborted))
            .count()
    }

    /// A Settings → MCP edit, as the editor's Save makes it.
    fn change_mcp_settings(&self) {
        let mut server = McpServerPublic::new("", "Ora Browser", McpConnectionKind::Network);
        server.url = Some("http://127.0.0.1:9/mcp".into());
        self.core
            .mcp
            .upsert(server, McpSecretPatch::default())
            .expect("upsert");
    }
}

async fn wait_for(mut cond: impl FnMut() -> bool, what: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !cond() {
        assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_parked_session_is_reloaded_on_the_first_prompt_after_a_settings_change() {
    let fx = fixture(Gates::default());

    let first = fx.send("one", "m-1").await;
    fx.settled(1).await;
    assert_eq!(
        fx.send("two", "m-2").await,
        first,
        "with nothing changed, the warm child takes the next prompt"
    );
    fx.settled(2).await;

    fx.change_mcp_settings();
    let reloaded = fx.send("three", "m-3").await;
    assert_ne!(
        reloaded, first,
        "a session from before the change must not take the prompt"
    );
    fx.settled(3).await;

    let started = fx.started();
    assert_eq!(started.len(), 2);
    assert!(started[0].servers.is_empty());
    assert_eq!(
        started[1].resume.as_deref(),
        Some(SESSION),
        "the reload continues the conversation rather than opening a blank one"
    );
    assert_eq!(started[1].servers, ["ora-browser"]);
    assert_eq!(fx.aborted(), 0, "replacing a parked session leaves no stub");

    // The replacement is current, so it takes the next prompt itself.
    assert_eq!(fx.send("four", "m-4").await, reloaded);
    fx.settled(4).await;
    assert_eq!(fx.started().len(), 2);
    fx.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_settings_change_never_cuts_off_a_working_turn() {
    let done = Arc::new(Notify::new());
    let fx = fixture(Gates {
        done: Some(done.clone()),
        ..Gates::default()
    });

    let first = fx.send("one", "m-1").await;
    wait_for(|| !fx.started().is_empty(), "the run to start").await;
    fx.change_mcp_settings();

    assert_eq!(
        fx.send("two", "m-2").await,
        first,
        "a prompt sent mid-turn still goes to the turn that is running"
    );
    done.notify_one();
    fx.settled(2).await;
    assert_eq!(fx.started().len(), 1);
    assert_eq!(fx.aborted(), 0);

    // The first prompt after the turn settles is the one that reloads.
    assert_ne!(fx.send("three", "m-3").await, first);
    fx.settled(3).await;
    assert_eq!(fx.started().len(), 2);
    fx.core.shutdown().await;
}

/// A prompt steered in mid-turn is still in the old child's mailbox when that
/// turn ends. Replacing the child there is a deliberate stop, which drops the
/// mailbox: the prompt would sit in the transcript looking sent and never run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompt_waiting_in_the_mailbox_keeps_its_child() {
    let done = Arc::new(Notify::new());
    let mailbox = Arc::new(Notify::new());
    let fx = fixture(Gates {
        done: Some(done.clone()),
        mailbox: Some(mailbox.clone()),
    });

    let first = fx.send("one", "m-1").await;
    wait_for(|| !fx.started().is_empty(), "the run to start").await;
    fx.change_mcp_settings();
    assert_eq!(fx.send("two", "m-2").await, first);
    done.notify_one();
    // Turn one is over, with "two" accepted but not yet started.
    wait_for(|| fx.completed() == 1, "turn one to complete").await;

    assert_eq!(
        fx.send("three", "m-3").await,
        first,
        "the child still owes \"two\" a turn"
    );
    mailbox.notify_one();
    fx.settled(3).await;
    assert_eq!(fx.started().len(), 1);
    let answered: Vec<String> = fx
        .entries()
        .iter()
        .filter(|e| e.role == MessageRole::Assistant)
        .flat_map(|e| e.parts.iter())
        .filter_map(|p| match p {
            MessagePart::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(answered, ["ack: one", "ack: two", "ack: three"]);

    // Nothing is owed any more, so the next prompt reloads.
    assert_ne!(fx.send("four", "m-4").await, first);
    fx.settled(4).await;
    assert_eq!(fx.started().len(), 2);
    fx.core.shutdown().await;
}

/// Steer commands (a typed answer, a Multitask wake) apply the same rule; the
/// executor's fallback dispatch is what then reloads the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_steer_into_a_stale_parked_session_falls_back_to_a_new_turn() {
    let fx = fixture(Gates::default());

    fx.send("one", "m-1").await;
    fx.settled(1).await;
    fx.change_mcp_settings();

    let outcome = fx
        .core
        .sessions
        .steer(CHAT, "two", Some("m-2".into()))
        .await
        .expect("steer");
    assert_eq!(outcome, SteerOutcome::NotSteerable);
    assert_eq!(fx.started().len(), 1);
    fx.core.shutdown().await;
}

/// Harnesses that read the user's MCP config themselves are never restarted
/// for a Settings → MCP change.
#[test]
fn only_acp_harnesses_are_reloaded() {
    assert!(zeron_engine::mcp_servers::takes_user_servers(HARNESS));
    for harness in [HarnessId::ClaudeCode, HarnessId::Codex] {
        assert!(!zeron_engine::mcp_servers::session_stale(
            "any-device",
            harness,
            u64::MAX,
            true
        ));
    }
}
