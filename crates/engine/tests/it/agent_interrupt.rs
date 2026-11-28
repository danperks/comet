//! An agent's message to a busy chat interrupts it.
//!
//! `send_message` sends a working chat `Steer { interrupt: true }`: the turn
//! in flight stops and the message starts the next one at once. A plain
//! steer waits for the agent to read its mailbox, which a turn-boundary
//! agent does only once the turn has ended and a step-boundary one only
//! once its open command returns, so "stop that" arrived after the work it
//! was meant to stop.
//!
//! What is checked here, on an agent that stops a turn in place and on one
//! whose runtime has to be replaced:
//! - the turn stops at once, its reply stamped `aborted`, the message after
//!   it in the transcript, and the new turn runs on the chat's run config;
//! - the chat's session row never shows the gap between the two turns, so a
//!   pushed reply and a blocking `send_message` both answer with the new
//!   turn rather than "was interrupted";
//! - a plain steer (`interrupt: false`) still waits, as it always has.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::json;
use tokio::sync::mpsc;

use zeron_doc::{
    MessagePart, MessageRole, MessageStatus, SessionCommandPayload, SessionCommandStatus,
    SessionMessageEntry,
};
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_harness::{Harness, HarnessError, RunControls, TurnControl};
use zeron_proto::chat_wait::{TurnEnd, TurnWatch};
use zeron_proto::{
    AgentEvent, ChatConfig, DoneStatus, HarnessId, Model, ReasoningLevel, RunRequest, SandboxLevel,
    SessionStatus, SteeringMode, ToolCall,
};

const WORKER: &str = "chat-interrupt-worker";
const LEAD: &str = "chat-interrupt-lead";

/// How the agent takes input, and how its turn stops.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shape {
    /// Reads steers between steps, and stops a turn in place: the runtime
    /// and its background work stay.
    StepInPlace,
    /// Reads prompts only between turns, and can't stop one: stopping it
    /// tears the runtime down.
    TurnBoundary,
}

#[derive(Default)]
struct Ledger {
    spawns: AtomicUsize,
    kills: AtomicUsize,
    /// Turn stops the runtime took in place.
    stops: AtomicUsize,
    /// Turns begun, across every runtime.
    turns: AtomicUsize,
    /// Every prompt an agent read, in order.
    read: Mutex<Vec<String>>,
    /// The request each runtime was started with.
    requests: Mutex<Vec<RunRequest>>,
    turn: Mutex<Option<TurnControl>>,
    /// Ends the open command.
    release: tokio::sync::Notify,
}

/// One persistent agent process per `run()`. A prompt containing `hold`
/// runs a command that stays open until released or stopped; any other is
/// answered at once. Turn `n` says `working on n` as it starts and
/// `reply n` once its command returns.
struct Agent {
    ledger: Arc<Ledger>,
    shape: Shape,
}

fn done(status: DoneStatus) -> AgentEvent {
    AgentEvent::Done {
        status,
        result: None,
        error: None,
        session_id: Some("provider-session".into()),
    }
}

#[async_trait]
impl Harness for Agent {
    fn id(&self) -> HarnessId {
        HarnessId::Mock
    }
    fn display_name(&self) -> &str {
        "Interruptible agent"
    }
    fn supports_steering(&self) -> bool {
        true
    }
    fn steering_mode(&self) -> SteeringMode {
        match self.shape {
            Shape::StepInPlace => SteeringMode::StepBoundary,
            Shape::TurnBoundary => SteeringMode::TurnBoundary,
        }
    }
    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        &[ReasoningLevel::Medium]
    }
    fn deterministic_turn_end(&self) -> bool {
        true
    }
    fn stops_turn_in_place(&self) -> bool {
        self.shape == Shape::StepInPlace
    }
    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        Ok(vec![])
    }
    async fn run(
        &self,
        request: RunRequest,
        mut controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        let ledger = self.ledger.clone();
        ledger.spawns.fetch_add(1, Ordering::SeqCst);
        ledger.requests.lock().unwrap().push(request.clone());
        *ledger.turn.lock().unwrap() = Some(controls.turn.clone());
        let (tx, rx) = mpsc::channel::<Result<AgentEvent, HarnessError>>(64);
        tokio::spawn(async move {
            let turn = controls.turn.clone();
            let send = |event: AgentEvent| {
                let tx = tx.clone();
                async move { tx.send(Ok(event)).await.is_ok() }
            };
            let _ = send(AgentEvent::SessionStarted {
                harness: HarnessId::Mock,
                model: "step".into(),
                tools: vec![],
                cwd: request.cwd.clone(),
                session_id: "provider-session".into(),
                assistant_message_id: format!("a-{}", uuid::Uuid::new_v4()),
            })
            .await;
            let mut next = Some(request.prompt.clone());
            loop {
                let prompt = match next.take() {
                    Some(prompt) => prompt,
                    // Parked: the next prompt comes by the mailbox.
                    None => tokio::select! {
                        _ = controls.interrupt.cancelled() => {
                            ledger.kills.fetch_add(1, Ordering::SeqCst);
                            return;
                        }
                        steer = controls.steering.recv() => {
                            let Some(steer) = steer else { return };
                            if !send(AgentEvent::Steered {
                                assistant_message_id: None,
                                next_assistant_message_id: None,
                            })
                            .await
                            {
                                return;
                            }
                            steer.prompt
                        }
                    },
                };
                let n = ledger.turns.fetch_add(1, Ordering::SeqCst) + 1;
                ledger.read.lock().unwrap().push(prompt.clone());
                let _ = send(AgentEvent::TextDelta {
                    text: format!("working on {n}"),
                })
                .await;
                if !prompt.contains("hold") {
                    let _ = send(AgentEvent::TextDelta {
                        text: format!(" reply {n}"),
                    })
                    .await;
                    if !send(done(DoneStatus::Completed)).await {
                        return;
                    }
                    continue;
                }
                let id = format!("call-{n}");
                let _ = send(AgentEvent::ToolCall {
                    id: id.clone(),
                    call: ToolCall::Exec {
                        command: "sleep 120".into(),
                    },
                })
                .await;
                let mut held = Vec::new();
                let stopped = loop {
                    tokio::select! {
                        biased;
                        _ = controls.interrupt.cancelled() => {
                            ledger.kills.fetch_add(1, Ordering::SeqCst);
                            let _ = send(done(DoneStatus::Interrupted)).await;
                            return;
                        }
                        _ = turn.stop_requested() => break true,
                        _ = ledger.release.notified() => break false,
                        steer = controls.steering.recv() => {
                            let Some(steer) = steer else { return };
                            held.push(steer.prompt);
                        }
                    }
                };
                let _ = send(AgentEvent::ToolResult {
                    id,
                    is_error: stopped,
                    output: None,
                    diff: None,
                    preview_paths: Vec::new(),
                    image_payloads: Vec::new(),
                    exit_code: None,
                })
                .await;
                if stopped {
                    ledger.stops.fetch_add(1, Ordering::SeqCst);
                    if !send(done(DoneStatus::Interrupted)).await {
                        return;
                    }
                    continue;
                }
                // The step boundary: steers that waited for the command.
                for prompt in held {
                    let _ = send(AgentEvent::Steered {
                        assistant_message_id: None,
                        next_assistant_message_id: None,
                    })
                    .await;
                    ledger.read.lock().unwrap().push(prompt);
                }
                let _ = send(AgentEvent::TextDelta {
                    text: format!("reply {n}"),
                })
                .await;
                if !send(done(DoneStatus::Completed)).await {
                    return;
                }
            }
        });
        Ok(
            futures::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|e| (e, rx)) })
                .boxed(),
        )
    }
}

struct World {
    core: EngineCore,
    ledger: Arc<Ledger>,
    _dir: tempfile::TempDir,
}

/// What the chats' rows say. The worker's first run asks for more than
/// this ([`first_request`]), so a turn that fell back to the row would show.
fn row_config() -> ChatConfig {
    ChatConfig {
        harness: HarnessId::Mock,
        model: Some("row-model".into()),
        reasoning: None,
        model_options: Default::default(),
        sandbox: SandboxLevel::WorkspaceWrite,
        access: Default::default(),
        plan: false,
    }
}

fn first_request(prompt: &str) -> RunRequest {
    RunRequest {
        mcp: None,
        env: Default::default(),
        prompt: prompt.into(),
        harness: Some(HarnessId::Mock),
        model: Some("run-model".into()),
        reasoning: Some(ReasoningLevel::Medium),
        model_options: Default::default(),
        cwd: "/tmp".into(),
        sandbox: SandboxLevel::DangerFullAccess,
        auto_approve: true,
        access: Default::default(),
        plan: false,
        code_mode: false,
        attachments: Vec::new(),
        worktree: None,
        resume: None,
        extra_mcp: Vec::new(),
        zeron_mcp_only: false,
    }
}

async fn world(shape: Shape) -> World {
    let ledger = Arc::new(Ledger::default());
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(Agent {
        ledger: ledger.clone(),
        shape,
    }));
    let dir = tempfile::tempdir().unwrap();
    let core = EngineCore::assemble(dir.path(), Arc::new(registry), HarnessId::Mock, None)
        .expect("engine core assembles");
    // As the engine's own boot says: this one serves no IPC port.
    core.sessions.set_no_ipc_port();
    for (chat, title) in [(WORKER, "Worker"), (LEAD, "Lead")] {
        core.workspace
            .create_chat(
                chat,
                None,
                Some(&core.device_id),
                Some(row_config()),
                Some("/tmp".into()),
            )
            .expect("chat row");
        // Pre-titled: the auto-titler never runs a request of its own.
        core.workspace.rename_chat(chat, title).expect("title");
    }
    World {
        core,
        ledger,
        _dir: dir,
    }
}

async fn wait_for(mut predicate: impl FnMut() -> bool, what: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while !predicate() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn text_of(entry: &SessionMessageEntry) -> String {
    entry
        .parts
        .iter()
        .filter_map(|part| match part {
            MessagePart::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

impl World {
    fn read(&self) -> Vec<String> {
        self.ledger.read.lock().unwrap().clone()
    }

    fn has_read(&self, needle: &str) -> bool {
        self.read().iter().any(|prompt| prompt.contains(needle))
    }

    fn entries(&self, chat: &str) -> Vec<SessionMessageEntry> {
        self.core
            .doc_host
            .open(chat)
            .ok()
            .and_then(|handle| handle.doc().read_entries().ok())
            .unwrap_or_default()
    }

    fn row(&self) -> zeron_proto::Session {
        self.core
            .sessions
            .session_status(WORKER)
            .expect("the worker's session row")
    }

    fn queued(&self) -> usize {
        self.core
            .doc_host
            .open(WORKER)
            .unwrap()
            .doc()
            .read_queue()
            .unwrap()
            .len()
    }

    fn steer(&self, prompt: &str, id: &str, interrupt: bool) -> String {
        self.core
            .doc_host
            .queue_command(
                WORKER,
                SessionCommandPayload::Steer {
                    prompt: prompt.into(),
                    message_id: Some(id.into()),
                    interrupt,
                },
            )
            .expect("queue the steer")
    }

    fn command(&self, id: &str) -> Option<(SessionCommandStatus, Option<String>)> {
        self.core
            .doc_host
            .open(WORKER)
            .unwrap()
            .doc()
            .read_commands()
            .unwrap()
            .into_iter()
            .find(|c| c.id == id)
            .map(|c| (c.status, c.resolution))
    }

    /// The worker mid-turn, its command open, holding background work.
    async fn busy(&self) -> TurnControl {
        self.core
            .doc_host
            .queue_command(
                WORKER,
                SessionCommandPayload::Run {
                    request: first_request("hold: run the suite"),
                    message_id: "m-first".into(),
                },
            )
            .expect("queue the first run");
        wait_for(
            || {
                self.read().len() == 1
                    && self.core.sessions.turn_in_flight(WORKER)
                    && self.entries(WORKER).iter().any(|e| {
                        e.role == MessageRole::Assistant
                            && e.status == Some(MessageStatus::Streaming)
                            && e.parts
                                .iter()
                                .any(|part| !matches!(part, MessagePart::Text { .. }))
                    })
            },
            "the worker's command to be open",
        )
        .await;
        let turn = self.ledger.turn.lock().unwrap().clone().unwrap();
        turn.set_background(1);
        turn
    }

    /// Follow the worker's session row the way a chat wait does, from the
    /// row as it stands now, with no settle window: the first turn end a
    /// follower of the rows would see.
    fn follow_turn_ends(&self) -> Arc<Mutex<Vec<TurnEnd>>> {
        let mut rows = self
            .core
            .workspace
            .merged_sessions_watch(self.core.sessions.watch_sessions());
        let baseline = rows
            .borrow_and_update()
            .iter()
            .find(|row| row.chat_id == WORKER)
            .cloned();
        let ends = Arc::new(Mutex::new(Vec::new()));
        let seen = ends.clone();
        tokio::spawn(async move {
            let mut watch = TurnWatch::default();
            while rows.changed().await.is_ok() {
                let row = rows
                    .borrow_and_update()
                    .iter()
                    .find(|row| row.chat_id == WORKER)
                    .cloned();
                if let Some(end) =
                    watch.observe(baseline.as_ref(), row.as_ref(), chrono::Utc::now())
                {
                    // A wait is over at the first end it sees.
                    seen.lock().unwrap().push(end);
                    return;
                }
            }
        });
        ends
    }

    /// The MCP tools an agent in `origin` (or a person's own client) calls.
    fn tools(&self, origin: Option<&str>) -> zeron_mcp::Tools {
        zeron_mcp::Tools::new(Arc::new(zeron_mcp::Zeron::with_client(
            zeron_rpc::memory_client(self.core.rpc_service()),
            zeron_mcp::Origin {
                chat_id: origin.map(str::to_owned),
                device_id: Some(self.core.device_id.clone()),
                ..Default::default()
            },
        )))
    }

    /// The stopped turn reads as stopped, `message_id` follows it, and the
    /// new turn's reply follows that.
    async fn assert_replaced_in_order(&self, message_id: &str) {
        wait_for(
            || {
                self.entries(WORKER).last().is_some_and(|e| {
                    e.role == MessageRole::Assistant && text_of(e).contains("working on 2")
                })
            },
            "the new turn's reply to begin",
        )
        .await;
        let entries = self.entries(WORKER);
        let at = |what: &str, found: Option<usize>| {
            found.unwrap_or_else(|| panic!("no {what} in {entries:#?}"))
        };
        let aborted = at(
            "aborted reply",
            entries.iter().position(|e| {
                e.role == MessageRole::Assistant && e.status == Some(MessageStatus::Aborted)
            }),
        );
        let message = at(
            "interrupting message",
            entries.iter().position(|e| e.id == message_id),
        );
        let next = at(
            "reply to the interrupting message",
            entries
                .iter()
                .rposition(|e| e.role == MessageRole::Assistant),
        );
        assert!(
            aborted < message && message < next,
            "stopped reply, then the message, then its reply: {aborted} {message} {next}"
        );
        assert!(text_of(&entries[aborted]).contains("working on 1"));
        assert_eq!(
            entries.iter().filter(|e| e.id == message_id).count(),
            1,
            "the message is in the transcript once"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interrupting_steer_stops_an_open_command_in_place_and_starts_the_next_turn() {
    let w = world(Shape::StepInPlace).await;
    let turn = w.busy().await;

    let command = w.steer("hold: do this instead", "m-urgent", true);
    wait_for(
        || w.has_read("do this instead"),
        "the message to be read without the command returning",
    )
    .await;
    wait_for(
        || {
            w.command(&command)
                .is_some_and(|(status, _)| status != SessionCommandStatus::Pending)
        },
        "the command to resolve",
    )
    .await;
    assert_eq!(
        w.command(&command),
        Some((
            SessionCommandStatus::Applied,
            Some("interrupted the turn".into())
        ))
    );
    assert_eq!(w.ledger.stops.load(Ordering::SeqCst), 1, "stopped in place");
    assert_eq!(w.ledger.kills.load(Ordering::SeqCst), 0, "no teardown");
    assert_eq!(
        w.ledger.spawns.load(Ordering::SeqCst),
        1,
        "the same runtime"
    );
    assert!(turn.background_live(), "its background work still runs");
    w.assert_replaced_in_order("m-urgent").await;

    // The new turn is in flight, and the row never said otherwise.
    let row = w.row();
    assert_eq!(row.status, SessionStatus::Working);
    assert_eq!(row.last_turn_outcome, None);
    assert!(w.core.sessions.turn_in_flight(WORKER));
    // It runs on the chat's run config, not the row's.
    let request = w.core.sessions.last_request(WORKER).unwrap();
    assert!(request.auto_approve);
    assert_eq!(request.sandbox, SandboxLevel::DangerFullAccess);
    assert_eq!(request.model.as_deref(), Some("run-model"));

    w.ledger.release.notify_one();
    wait_for(
        || w.row().status == SessionStatus::Idle,
        "the new turn to finish",
    )
    .await;
    let row = w.row();
    assert_eq!(
        row.last_turn_outcome.map(|o| o.status),
        Some(DoneStatus::Completed)
    );
    assert!(row.last_completed_turn.is_some());
    let entries = w.entries(WORKER);
    assert!(text_of(entries.last().unwrap()).contains("reply 2"));
    w.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interrupting_steer_replaces_the_turn_of_an_agent_that_reads_only_between_turns() {
    let w = world(Shape::TurnBoundary).await;
    let _turn = w.busy().await;

    w.steer("hold: do this instead", "m-urgent", true);
    wait_for(
        || w.has_read("do this instead"),
        "the message to be read without the turn ending",
    )
    .await;
    // No in-place stop here: the runtime was replaced.
    assert_eq!(w.ledger.stops.load(Ordering::SeqCst), 0);
    assert_eq!(w.ledger.kills.load(Ordering::SeqCst), 1);
    assert_eq!(w.ledger.spawns.load(Ordering::SeqCst), 2);
    w.assert_replaced_in_order("m-urgent").await;
    assert_eq!(w.queued(), 0, "nothing was held for the turn's end");

    // The new runtime starts on the stopped one's run config.
    let requests = w.ledger.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].prompt, "hold: do this instead");
    assert!(requests[1].auto_approve, "auto-approve is kept");
    assert_eq!(requests[1].sandbox, SandboxLevel::DangerFullAccess);
    assert_eq!(requests[1].model.as_deref(), Some("run-model"));
    assert_eq!(requests[1].reasoning, Some(ReasoningLevel::Medium));
    assert_eq!(requests[1].cwd, requests[0].cwd);
    assert_eq!(
        requests[1].resume.as_deref(),
        Some("provider-session"),
        "the same conversation"
    );

    let row = w.row();
    assert_eq!(row.status, SessionStatus::Working);
    assert_eq!(row.last_turn_outcome, None);

    w.ledger.release.notify_one();
    wait_for(
        || w.row().status == SessionStatus::Idle,
        "the new turn to finish",
    )
    .await;
    assert_eq!(
        w.row().last_turn_outcome.map(|o| o.status),
        Some(DoneStatus::Completed)
    );
    w.core.shutdown().await;
}

/// With nothing running there is nothing to stop: the message is the next
/// turn, on the last run's config.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_interrupting_steer_to_an_idle_chat_is_its_next_turn() {
    let w = world(Shape::TurnBoundary).await;
    let _turn = w.busy().await;
    w.ledger.release.notify_one();
    wait_for(
        || w.row().status == SessionStatus::Idle,
        "the first turn to finish",
    )
    .await;

    let command = w.steer("and now this", "m-next", true);
    wait_for(|| w.has_read("and now this"), "the next turn").await;
    wait_for(
        || {
            w.command(&command)
                .is_some_and(|(status, _)| status != SessionCommandStatus::Pending)
                && w.row().status == SessionStatus::Idle
                && w.entries(WORKER)
                    .last()
                    .is_some_and(|e| text_of(e).contains("reply 2"))
        },
        "the next turn to finish",
    )
    .await;
    assert_eq!(
        w.command(&command),
        Some((
            SessionCommandStatus::Applied,
            Some("queued as new turn".into())
        ))
    );
    assert_eq!(w.ledger.stops.load(Ordering::SeqCst), 0);
    assert_eq!(w.ledger.kills.load(Ordering::SeqCst), 0);
    assert!(
        !w.entries(WORKER)
            .iter()
            .any(|e| e.status == Some(MessageStatus::Aborted)),
        "nothing was stopped"
    );
    assert!(w.core.sessions.last_request(WORKER).unwrap().auto_approve);
    w.core.shutdown().await;
}

/// `interrupt: false` is the steer it always was: a step-boundary agent
/// reads it when its command returns.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plain_steer_still_waits_for_the_command() {
    let w = world(Shape::StepInPlace).await;
    let turn = w.busy().await;

    w.steer("when you can", "m-plain", false);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(w.read().len(), 1, "it waits for the command");
    assert_eq!(w.ledger.stops.load(Ordering::SeqCst), 0, "nothing stopped");
    assert_eq!(w.row().status, SessionStatus::Working);

    w.ledger.release.notify_one();
    wait_for(
        || w.has_read("when you can"),
        "the steer at the step boundary",
    )
    .await;
    wait_for(
        || w.row().status == SessionStatus::Idle,
        "the turn to finish",
    )
    .await;
    assert_eq!(w.ledger.stops.load(Ordering::SeqCst), 0);
    assert_eq!(w.ledger.kills.load(Ordering::SeqCst), 0);
    assert_eq!(w.ledger.spawns.load(Ordering::SeqCst), 1);
    assert!(turn.background_live());
    assert!(
        !w.entries(WORKER)
            .iter()
            .any(|e| e.status == Some(MessageStatus::Aborted)),
        "the command's turn was not stopped"
    );
    w.core.shutdown().await;
}

/// ... and a turn-boundary agent gets it when its turn ends: held in the
/// queue meanwhile, the turn left alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plain_steer_to_a_turn_boundary_agent_is_still_held_for_the_turns_end() {
    let w = world(Shape::TurnBoundary).await;
    let _turn = w.busy().await;

    w.steer("when you can", "m-plain", false);
    wait_for(|| w.queued() == 1, "the steer to be held").await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(w.read().len(), 1, "the turn is left alone");
    assert_eq!(w.ledger.kills.load(Ordering::SeqCst), 0);
    assert_eq!(w.row().status, SessionStatus::Working);

    w.ledger.release.notify_one();
    wait_for(
        || w.has_read("when you can"),
        "the steer once the turn has ended",
    )
    .await;
    assert_eq!(w.queued(), 0);
    let entries = w.entries(WORKER);
    assert!(
        entries.iter().any(|e| text_of(e).contains("reply 1"))
            && !entries
                .iter()
                .any(|e| e.status == Some(MessageStatus::Aborted)),
        "its turn finished on its own: {entries:#?}"
    );
    w.core.shutdown().await;
}

/// Only the replaced turn's end is kept off the row: stopping the turn
/// that took its place shows as any stop does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_the_new_turn_shows_on_the_row() {
    let w = world(Shape::StepInPlace).await;
    let _turn = w.busy().await;
    w.steer("hold: do this instead", "m-urgent", true);
    wait_for(
        || w.has_read("do this instead") && w.core.sessions.turn_in_flight(WORKER),
        "the new turn",
    )
    .await;
    w.assert_replaced_in_order("m-urgent").await;
    let ends = w.follow_turn_ends();

    w.core.sessions.stop_turn(WORKER).await.unwrap();
    wait_for(
        || w.row().status == SessionStatus::Idle,
        "the stop to settle",
    )
    .await;
    assert_eq!(
        w.row().last_turn_outcome.map(|o| o.status),
        Some(DoneStatus::Interrupted)
    );
    wait_for(
        || *ends.lock().unwrap() == vec![TurnEnd::Interrupted],
        "the stop to reach the row's followers",
    )
    .await;
    assert_eq!(w.ledger.stops.load(Ordering::SeqCst), 2);
    w.core.shutdown().await;
}

/// `send_message` from another chat, as an agent calls it: the busy worker
/// is interrupted, and the reply Zeron pushes back to the sender is the new
/// turn's, once it has finished. The stopped turn is never reported.
async fn a_pushed_reply_is_the_new_turns(shape: Shape) {
    let w = world(shape).await;
    let _turn = w.busy().await;
    let ends = w.follow_turn_ends();
    let lead = w.tools(Some(LEAD));

    let sent = lead
        .call(
            "send_message",
            json!({ "chat": WORKER, "text": "hold: stop testing, ship it" }),
        )
        .await
        .expect("send_message");
    assert_eq!(sent["sent"]["delivery"], "interrupt", "{sent}");
    assert_eq!(sent["reply"]["mode"], "push", "{sent}");
    wait_for(
        || w.has_read("stop testing, ship it"),
        "the worker to read the message without finishing its turn",
    )
    .await;

    // Longer than a pushed reply waits to tell an interrupt from a turn
    // that is being replaced: the new turn is still running, and the
    // sender has heard nothing.
    tokio::time::sleep(Duration::from_millis(2_200)).await;
    assert!(
        w.entries(LEAD).is_empty(),
        "nothing reaches the sender before the new turn ends: {:#?}",
        w.entries(LEAD)
    );
    assert_eq!(*ends.lock().unwrap(), Vec::<TurnEnd>::new());
    assert_eq!(w.row().status, SessionStatus::Working);

    w.ledger.release.notify_one();
    wait_for(
        || w.read().iter().any(|p| p.contains("Its turn finished")),
        "the reply to reach the sender",
    )
    .await;
    let pushed: Vec<String> = w
        .read()
        .into_iter()
        .filter(|p| p.contains("Its turn "))
        .collect();
    assert_eq!(pushed.len(), 1, "one reply: {pushed:#?}");
    assert!(pushed[0].contains("reply 2"), "{}", pushed[0]);
    assert!(!pushed[0].contains("was interrupted"), "{}", pushed[0]);
    assert_eq!(
        *ends.lock().unwrap(),
        vec![TurnEnd::Completed],
        "the worker's row showed one turn end, the new turn's"
    );
    w.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pushed_reply_is_the_new_turns_when_the_turn_stops_in_place() {
    a_pushed_reply_is_the_new_turns(Shape::StepInPlace).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pushed_reply_is_the_new_turns_when_the_runtime_is_replaced() {
    a_pushed_reply_is_the_new_turns(Shape::TurnBoundary).await;
}

/// `send_message` with `reply: wait` blocks through the replacement and
/// returns the new turn's reply, not "interrupted".
async fn a_blocking_send_waits_for_the_new_turn(shape: Shape) {
    let w = world(shape).await;
    let _turn = w.busy().await;
    let tools = w.tools(None);

    let call = tools.call(
        "send_message",
        json!({
            "chat": WORKER, "text": "hold: what is the status?",
            "reply": "wait", "timeout_secs": 30
        }),
    );
    tokio::pin!(call);
    let early = tokio::select! {
        ended = &mut call => Some(ended),
        _ = async {
            wait_for(
                || w.has_read("what is the status?"),
                "the worker to read the message without finishing its turn",
            )
            .await;
            tokio::time::sleep(Duration::from_millis(400)).await;
        } => None,
    };
    assert!(
        early.is_none(),
        "the stopped turn does not end the wait: {early:?}"
    );

    w.ledger.release.notify_one();
    let sent = tokio::time::timeout(Duration::from_secs(20), call)
        .await
        .expect("the wait to end with the new turn")
        .expect("send_message");
    assert_eq!(sent["sent"]["delivery"], "interrupt", "{sent}");
    assert_eq!(sent["turn"]["outcome"], "completed", "{sent}");
    let replies: Vec<&str> = sent["turn"]["replies"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|reply| reply["text"].as_str())
        .collect();
    assert_eq!(replies.len(), 1, "only the new turn: {sent}");
    assert!(replies[0].contains("reply 2"), "{sent}");
    w.core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_blocking_send_waits_for_the_new_turn_when_the_turn_stops_in_place() {
    a_blocking_send_waits_for_the_new_turn(Shape::StepInPlace).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_blocking_send_waits_for_the_new_turn_when_the_runtime_is_replaced() {
    a_blocking_send_waits_for_the_new_turn(Shape::TurnBoundary).await;
}

/// "Send now" replaces the turn the same way, and the chat's row doesn't
/// show the gap there either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_now_does_not_show_the_stopped_turn_on_the_row_either() {
    let w = world(Shape::TurnBoundary).await;
    let _turn = w.busy().await;
    let ends = w.follow_turn_ends();
    let row = w
        .core
        .doc_host
        .queue_message(WORKER, "hold: this one first", Vec::new())
        .expect("queue a row");
    wait_for(|| w.queued() == 1, "the row to be held").await;

    assert!(w.core.doc_host.send_queued_now(WORKER, &row).await.unwrap());
    wait_for(|| w.has_read("this one first"), "the row's turn").await;
    assert_eq!(w.row().status, SessionStatus::Working);
    assert_eq!(w.row().last_turn_outcome, None);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(*ends.lock().unwrap(), Vec::<TurnEnd>::new());

    w.ledger.release.notify_one();
    wait_for(
        || *ends.lock().unwrap() == vec![TurnEnd::Completed],
        "the row's turn to end",
    )
    .await;
    w.core.shutdown().await;
}
