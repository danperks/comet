//! Cursor's ACP extension methods (`cursor/ask_question`, `cursor/create_plan`,
//! `cursor/update_todos`, `cursor/task`, `cursor/generate_image`) end to end
//! against `tests/fixtures/fake-cursor-ext.py`: a fake `cursor-agent acp`
//! that sends them as the CLI does and records the exact answer it got back.

#![cfg(unix)]

use std::path::PathBuf;
use std::time::Duration;

use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use zeron_harness::{
    AcpHarness, CancellationToken, Harness, HarnessError, RunControls, SteerMessage, TurnControl,
};
use zeron_proto::{
    AccessMode, AgentEvent, DoneStatus, LIVE_PLAN_TOOL_ID, RunRequest, SandboxLevel, TodoStatus,
    ToolCall, UserInputAnswer, UserInputQuestion,
};

const WAIT: Duration = Duration::from_secs(20);

fn fixture_path() -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("fake-cursor-ext.py");
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
    path
}

/// Questions the run asked, each with the sender that answers it.
type Asked = (
    Vec<UserInputQuestion>,
    oneshot::Sender<Vec<UserInputAnswer>>,
);

/// One turn of the fake agent playing `script`.
struct Run {
    stream: BoxStream<'static, Result<AgentEvent, HarnessError>>,
    asked: mpsc::UnboundedReceiver<Asked>,
    events: Vec<AgentEvent>,
    done: Option<DoneStatus>,
    log: PathBuf,
    turn: TurnControl,
    interrupt: CancellationToken,
    _steer: mpsc::Sender<SteerMessage>,
    _dir: tempfile::TempDir,
}

impl Run {
    async fn cursor(script: Value) -> Self {
        Self::start(AcpHarness::cursor_agent(), script).await
    }

    /// In full access, where nothing but a question is asked of the person.
    async fn start(harness: AcpHarness, script: Value) -> Self {
        Self::start_in(harness, script, None, false).await
    }

    /// A Cursor run in `access`, asking as that mode does, and in plan mode
    /// when `plan`.
    async fn cursor_in(script: Value, access: AccessMode, plan: bool) -> Self {
        Self::start_in(AcpHarness::cursor_agent(), script, Some(access), plan).await
    }

    async fn start_in(
        harness: AcpHarness,
        script: Value,
        access: Option<AccessMode>,
        plan: bool,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("answers.jsonl");
        let (asked_tx, asked) = mpsc::unbounded_channel();
        let (steer_tx, steer_rx) = mpsc::channel(8);
        let interrupt = CancellationToken::new();
        let turn = TurnControl::default();
        let controls = RunControls {
            realtime: None,
            execution_lease: None,
            request_input: Box::new(move |questions| {
                let (tx, rx) = oneshot::channel();
                let _ = asked_tx.send((questions, tx));
                rx
            }),
            steering: steer_rx,
            interrupt: interrupt.clone(),
            turn: turn.clone(),
        };
        let request = RunRequest {
            mcp: None,
            prompt: "go".into(),
            harness: None,
            model: None,
            reasoning: None,
            model_options: serde_json::Map::new(),
            cwd: dir.path().display().to_string(),
            sandbox: SandboxLevel::WorkspaceWrite,
            auto_approve: access.is_none(),
            access: access.unwrap_or_default(),
            plan,
            code_mode: false,
            attachments: Vec::new(),
            worktree: None,
            resume: None,
            env: [
                ("FAKE_CURSOR_SCRIPT".to_owned(), script.to_string()),
                ("FAKE_CURSOR_LOG".to_owned(), log.display().to_string()),
            ]
            .into_iter()
            .collect(),
            extra_mcp: Vec::new(),
        };
        let stream = harness
            .with_executable(fixture_path())
            .with_sessions_root(dir.path().join("sessions"))
            .run(request, controls)
            .await
            .expect("run starts");
        Self {
            stream,
            asked,
            events: Vec::new(),
            done: None,
            log,
            turn,
            interrupt,
            _steer: steer_tx,
            _dir: dir,
        }
    }

    fn note(&mut self, event: Option<Result<AgentEvent, HarnessError>>) {
        let event = event.expect("stream open").expect("stream event");
        if let AgentEvent::Done { status, error, .. } = &event {
            assert!(self.done.is_none(), "a second Done");
            assert_ne!(*status, DoneStatus::Errored, "{error:?}");
            self.done = Some(*status);
        }
        self.events.push(event);
    }

    /// The next thing the run asks the person.
    async fn question(&mut self) -> Asked {
        tokio::time::timeout(WAIT, async {
            loop {
                tokio::select! {
                    asked = self.asked.recv() => return asked.expect("bridge open"),
                    event = self.stream.next() => {
                        self.note(event);
                        assert!(self.done.is_none(), "the turn ended before it asked");
                    }
                }
            }
        })
        .await
        .expect("asked in time")
    }

    /// Read the run on until `seen` holds. A question comes over the input
    /// bridge, not the stream, so it can be heard before the events that
    /// came ahead of it have been read.
    async fn until(&mut self, seen: impl Fn(&Self) -> bool) {
        tokio::time::timeout(WAIT, async {
            while !seen(self) {
                let event = self.stream.next().await;
                self.note(event);
                assert!(self.done.is_none(), "the turn ended first");
            }
        })
        .await
        .expect("seen in time");
    }

    /// Give the run `quiet` to move on; it must not, while a question waits.
    async fn assert_blocked(&mut self, quiet: Duration) {
        let moved = tokio::time::timeout(quiet, async {
            loop {
                let event = self.stream.next().await;
                self.note(event);
                if self.done.is_some() {
                    return;
                }
            }
        })
        .await;
        assert!(
            moved.is_err(),
            "the turn ended with the question unanswered"
        );
        assert_eq!(
            self.answers(),
            Vec::<Value>::new(),
            "answered before the person did"
        );
    }

    /// Run the turn to its end.
    async fn finish(&mut self) -> DoneStatus {
        tokio::time::timeout(WAIT, async {
            while self.done.is_none() {
                let event = self.stream.next().await;
                self.note(event);
            }
        })
        .await
        .expect("turn finished in time");
        self.done.unwrap()
    }

    /// Every answer the agent got, as it arrived on the wire.
    fn answers(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect(line))
            .collect()
    }

    fn texts(&self) -> String {
        self.events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TextDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }
}

fn answer(question: &UserInputQuestion, labels: &[&str]) -> UserInputAnswer {
    UserInputAnswer {
        question_id: question.id.clone(),
        labels: labels.iter().map(|l| (*l).to_owned()).collect(),
    }
}

fn ask(questions: Value) -> Value {
    json!([
        { "request": "cursor/ask_question", "params": {
            "toolCallId": "ask_1", "title": "Need input", "questions": questions,
        } },
        { "text": "after the question" },
    ])
}

fn mode_question() -> Value {
    json!({
        "id": "q1",
        "prompt": "Which mode?",
        "options": [{ "id": "agent", "label": "Agent" }, { "id": "plan", "label": "Plan" }],
        "allowMultiple": false,
    })
}

fn targets_question() -> Value {
    json!({
        "id": "q2",
        "prompt": "Which targets?",
        "options": [
            { "id": "ios", "label": "iOS" },
            { "id": "mac", "label": "macOS" },
            { "id": "web", "label": "Web" },
        ],
        "allowMultiple": true,
    })
}

#[tokio::test]
async fn cursor_ext_ask_question_blocks_until_the_user_answers() {
    let mut run = Run::cursor(ask(json!([mode_question()]))).await;
    let (questions, reply) = run.question().await;
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].header, "Need input");
    assert_eq!(questions[0].question, "Which mode?");
    assert_eq!(questions[0].options, ["Agent", "Plan"]);
    assert!(!questions[0].multi_select);

    run.assert_blocked(Duration::from_millis(400)).await;
    assert_eq!(run.texts(), "", "the tool ran on without its answer");

    reply.send(vec![answer(&questions[0], &["Plan"])]).unwrap();
    assert_eq!(run.finish().await, DoneStatus::Completed);
    assert_eq!(
        run.answers(),
        [
            json!({ "method": "cursor/ask_question", "result": { "outcome": {
            "outcome": "answered",
            "answers": [{ "questionId": "q1", "selectedOptionIds": ["plan"] }],
        } } })
        ]
    );
    assert_eq!(run.texts(), "after the question");
}

#[tokio::test]
async fn cursor_ext_ask_question_answers_several_questions_and_selections() {
    let mut run = Run::cursor(ask(json!([mode_question(), targets_question()]))).await;
    let (questions, reply) = run.question().await;
    assert_eq!(questions.len(), 2, "one dialog for the whole request");
    assert!(questions[1].multi_select);
    assert_eq!(questions[1].options, ["iOS", "macOS", "Web"]);
    reply
        .send(vec![
            answer(&questions[1], &["Web", "iOS"]),
            answer(&questions[0], &["Agent"]),
        ])
        .unwrap();
    assert_eq!(run.finish().await, DoneStatus::Completed);
    assert_eq!(
        run.answers(),
        [
            json!({ "method": "cursor/ask_question", "result": { "outcome": {
            "outcome": "answered",
            "answers": [
                { "questionId": "q1", "selectedOptionIds": ["agent"] },
                { "questionId": "q2", "selectedOptionIds": ["web", "ios"] },
            ],
        } } })
        ]
    );
}

/// The wire has nowhere to put typed text, so it goes back as the reason of
/// a skip, which is what the model is shown.
#[tokio::test]
async fn cursor_ext_ask_question_sends_the_users_own_words_as_the_skip_reason() {
    let mut run = Run::cursor(ask(json!([mode_question(), targets_question()]))).await;
    let (questions, reply) = run.question().await;
    reply
        .send(vec![
            answer(&questions[0], &["Neither: stay in ask mode"]),
            answer(&questions[1], &["macOS"]),
        ])
        .unwrap();
    assert_eq!(run.finish().await, DoneStatus::Completed);
    assert_eq!(
        run.answers(),
        [
            json!({ "method": "cursor/ask_question", "result": { "outcome": {
            "outcome": "skipped",
            "reason": "The user answered in their own words instead of picking from the options:\n\
                       - Which mode?: Neither: stay in ask mode\n\
                       - Which targets?: macOS",
        } } })
        ]
    );
}

#[tokio::test]
async fn cursor_ext_ask_question_closed_unanswered_does_not_wedge_the_turn() {
    // The person closed the dialog: no answers.
    let mut run = Run::cursor(ask(json!([mode_question()]))).await;
    let (_questions, reply) = run.question().await;
    reply.send(Vec::new()).unwrap();
    assert_eq!(run.finish().await, DoneStatus::Completed);
    assert_eq!(
        run.answers(),
        [
            json!({ "method": "cursor/ask_question", "result": { "outcome": { "outcome": "skipped" } } })
        ]
    );
    assert_eq!(run.texts(), "after the question");

    // The bridge went away without answering.
    let mut run = Run::cursor(ask(json!([mode_question()]))).await;
    let (_questions, reply) = run.question().await;
    drop(reply);
    assert_eq!(run.finish().await, DoneStatus::Completed);
    assert_eq!(
        run.answers(),
        [
            json!({ "method": "cursor/ask_question", "result": { "outcome": { "outcome": "cancelled" } } })
        ]
    );
    assert_eq!(run.texts(), "after the question");
}

#[tokio::test]
async fn cursor_ext_stopping_the_turn_cancels_a_waiting_question() {
    let mut run = Run::cursor(ask(json!([mode_question()]))).await;
    let (_questions, _reply) = run.question().await;
    run.turn.stop_turn();
    assert_eq!(run.finish().await, DoneStatus::Interrupted);
    assert_eq!(
        run.answers(),
        [
            json!({ "method": "cursor/ask_question", "result": { "outcome": { "outcome": "cancelled" } } })
        ]
    );
}

#[tokio::test]
async fn cursor_ext_interrupting_the_run_cancels_a_waiting_question() {
    let mut run = Run::cursor(ask(json!([mode_question()]))).await;
    let (_questions, _reply) = run.question().await;
    run.interrupt.cancel();
    assert_eq!(run.finish().await, DoneStatus::Interrupted);
    assert_eq!(
        run.answers(),
        [
            json!({ "method": "cursor/ask_question", "result": { "outcome": { "outcome": "cancelled" } } })
        ]
    );
}

fn tool_call(id: &str, title: &str, raw_input: Value) -> Value {
    json!({ "update": {
        "sessionUpdate": "tool_call", "toolCallId": id, "title": title,
        "kind": "other", "status": "pending", "rawInput": raw_input,
    } })
}

fn completed(id: &str) -> Value {
    json!({ "update": {
        "sessionUpdate": "tool_call_update", "toolCallId": id, "status": "completed",
    } })
}

fn calls<'a>(events: &'a [AgentEvent], id: &str) -> Vec<&'a ToolCall> {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ToolCall {
                id: call,
                call: typed,
            } if call == id => Some(typed),
            _ => None,
        })
        .collect()
}

fn results<'a>(events: &'a [AgentEvent], id: &str) -> Vec<&'a AgentEvent> {
    events
        .iter()
        .filter(|event| matches!(event, AgentEvent::ToolResult { id: result, .. } if result == id))
        .collect()
}

fn checklist(call: &ToolCall) -> Vec<(&str, TodoStatus)> {
    match call {
        ToolCall::Todo { items } => items
            .iter()
            .map(|item| (item.text.as_str(), item.status()))
            .collect(),
        other => panic!("expected a checklist, got {other:?}"),
    }
}

/// In full access a plan hand-off is accepted unasked: answered at once in
/// the CLI's shape, with the write-up and its steps in the transcript.
#[tokio::test]
async fn cursor_ext_create_plan_is_accepted_and_shown() {
    let plan = "# Auth rework\n\n1. Move sessions to the new store.\n2. Delete the old one.";
    let mut run = Run::cursor(json!([
        // The CLI's own card for the tool carries no plan text.
        { "update": {
            "sessionUpdate": "tool_call", "toolCallId": "plan_1",
            "title": "Create Plan: Auth rework", "kind": "other", "status": "pending",
        } },
        { "request": "cursor/create_plan", "params": {
            "toolCallId": "plan_1",
            "name": "Auth rework",
            "overview": "Swap the session store",
            "plan": plan,
            "todos": [
                { "id": "a", "content": "Move sessions", "status": "in_progress" },
                { "id": "b", "content": "Delete the old store", "status": "pending" },
            ],
            "isProject": false,
        } },
        completed("plan_1"),
        { "text": "planned" },
    ]))
    .await;
    assert_eq!(run.finish().await, DoneStatus::Completed);
    assert!(run.asked.try_recv().is_err(), "full access asks nothing");
    assert_eq!(
        run.answers(),
        [
            json!({ "method": "cursor/create_plan", "result": { "outcome": { "outcome": "accepted" } } })
        ]
    );
    assert_eq!(run.texts(), "planned");

    let written = calls(&run.events, "plan_1");
    let write_up = written
        .iter()
        .find_map(|call| zeron_proto::plan::plan_markdown(call))
        .expect("the plan's write-up reaches the transcript");
    assert_eq!(write_up, plan);
    assert_eq!(
        results(&run.events, "plan_1").len(),
        1,
        "closed by the CLI's own update"
    );

    let steps = calls(&run.events, LIVE_PLAN_TOOL_ID);
    assert_eq!(steps.len(), 1);
    assert_eq!(
        checklist(steps[0]),
        [
            ("Move sessions", TodoStatus::InProgress),
            ("Delete the old store", TodoStatus::Pending),
        ]
    );
    assert_eq!(results(&run.events, LIVE_PLAN_TOOL_ID).len(), 1);
}

const PLAN: &str = "# Auth rework\n\n1. Move sessions to the new store.\n2. Delete the old one.";

/// A turn that says its session mode, hands a plan off and goes on.
fn plan_hand_off() -> Value {
    json!([
        { "mode": true },
        { "update": {
            "sessionUpdate": "tool_call", "toolCallId": "plan_1",
            "title": "Create Plan: Auth rework", "kind": "other", "status": "pending",
        } },
        { "request": "cursor/create_plan", "params": {
            "toolCallId": "plan_1",
            "name": "Auth rework",
            "plan": PLAN,
            "todos": [{ "id": "a", "content": "Move sessions", "status": "pending" }],
        } },
        completed("plan_1"),
        { "text": "planned" },
    ])
}

fn plan_answer(outcome: Value) -> Vec<Value> {
    vec![json!({ "method": "cursor/create_plan", "result": { "outcome": outcome } })]
}

/// Outside full access the plan is the person's to approve: shown, asked
/// about through the run's input bridge, and the tool held until they say.
#[tokio::test]
async fn cursor_ext_create_plan_waits_for_approval_in_auto_accept_edits() {
    let ask = || async {
        let mut run = Run::cursor_in(plan_hand_off(), AccessMode::AutoAcceptEdits, false).await;
        let (questions, reply) = run.question().await;
        assert_eq!(questions.len(), 1);
        assert_eq!(questions[0].header, "Approve plan");
        assert_eq!(
            questions[0].question,
            "Cursor wants to go ahead with its plan \u{201c}Auth rework\u{201d}. Allow it?"
        );
        assert_eq!(questions[0].options, ["Yes", "No"]);
        (run, questions, reply)
    };

    let (mut run, questions, reply) = ask().await;
    // Shown before it is decided, and not gone ahead with.
    run.until(|run| {
        let shown = |id| !calls(&run.events, id).is_empty();
        shown("plan_1") && shown(LIVE_PLAN_TOOL_ID)
    })
    .await;
    run.assert_blocked(Duration::from_millis(400)).await;
    assert_eq!(run.texts(), "mode=agent;");
    let shown = calls(&run.events, "plan_1");
    assert_eq!(
        shown
            .iter()
            .find_map(|call| zeron_proto::plan::plan_markdown(call)),
        Some(PLAN)
    );
    assert_eq!(calls(&run.events, LIVE_PLAN_TOOL_ID).len(), 1);
    reply.send(vec![answer(&questions[0], &["Yes"])]).unwrap();
    assert_eq!(run.finish().await, DoneStatus::Completed);
    assert_eq!(run.answers(), plan_answer(json!({ "outcome": "accepted" })));
    assert_eq!(run.texts(), "mode=agent;planned");

    let (mut run, questions, reply) = ask().await;
    reply.send(vec![answer(&questions[0], &["No"])]).unwrap();
    assert_eq!(run.finish().await, DoneStatus::Completed);
    assert_eq!(
        run.answers(),
        plan_answer(
            json!({ "outcome": "rejected", "reason": "The user did not approve the plan." })
        )
    );

    // Anything typed instead is why not, for the agent to revise by.
    let (mut run, questions, reply) = ask().await;
    reply
        .send(vec![answer(&questions[0], &["Keep the old store for now"])])
        .unwrap();
    assert_eq!(run.finish().await, DoneStatus::Completed);
    assert_eq!(
        run.answers(),
        plan_answer(json!({ "outcome": "rejected", "reason": "Keep the old store for now" }))
    );

    // Closed unanswered, or stopped while it waits: cancelled, not wedged.
    let (mut run, _questions, reply) = ask().await;
    drop(reply);
    assert_eq!(run.finish().await, DoneStatus::Completed);
    assert_eq!(
        run.answers(),
        plan_answer(json!({ "outcome": "cancelled" }))
    );

    let (mut run, _questions, _reply) = ask().await;
    run.turn.stop_turn();
    assert_eq!(run.finish().await, DoneStatus::Interrupted);
    assert_eq!(
        run.answers(),
        plan_answer(json!({ "outcome": "cancelled" }))
    );
}

/// A plan run is in the CLI's plan mode, where the plan is what the turn is
/// for: asked about in Auto-accept edits, accepted unasked in full access.
#[tokio::test]
async fn cursor_ext_create_plan_in_plan_mode_follows_the_access_mode() {
    let mut run = Run::cursor_in(plan_hand_off(), AccessMode::AutoAcceptEdits, true).await;
    let (questions, reply) = run.question().await;
    assert_eq!(questions[0].header, "Approve plan");
    run.until(|run| !run.texts().is_empty()).await;
    assert_eq!(run.texts(), "mode=plan;", "the session is in plan mode");
    reply.send(vec![answer(&questions[0], &["Yes"])]).unwrap();
    assert_eq!(run.finish().await, DoneStatus::Completed);
    assert_eq!(run.answers(), plan_answer(json!({ "outcome": "accepted" })));
    assert_eq!(run.texts(), "mode=plan;planned");

    let mut run = Run::cursor_in(plan_hand_off(), AccessMode::AutoAcceptEdits, true).await;
    let (questions, reply) = run.question().await;
    reply.send(vec![answer(&questions[0], &["No"])]).unwrap();
    assert_eq!(run.finish().await, DoneStatus::Completed);
    assert_eq!(
        run.answers(),
        plan_answer(
            json!({ "outcome": "rejected", "reason": "The user did not approve the plan." })
        )
    );

    let mut run = Run::cursor_in(plan_hand_off(), AccessMode::FullAccess, true).await;
    assert_eq!(run.finish().await, DoneStatus::Completed);
    assert!(run.asked.try_recv().is_err(), "full access asks nothing");
    assert_eq!(run.answers(), plan_answer(json!({ "outcome": "accepted" })));
    assert_eq!(run.texts(), "mode=plan;planned");
}

#[tokio::test]
async fn cursor_ext_update_todos_shows_the_merged_list_and_is_answered() {
    let mut run = Run::cursor(json!([
        tool_call("todo_1", "Update TODOs: Set up, Add auth", json!({ "_toolName": "updateTodos" })),
        completed("todo_1"),
        { "request": "cursor/update_todos", "params": {
            "toolCallId": "todo_1",
            "merge": false,
            "todos": [
                { "id": "1", "content": "Set up", "status": "completed" },
                { "id": "2", "content": "Add auth", "status": "in_progress" },
            ],
        } },
        tool_call("todo_2", "Update TODOs: Ship", json!({ "_toolName": "updateTodos" })),
        completed("todo_2"),
        { "request": "cursor/update_todos", "params": {
            "toolCallId": "todo_2",
            "merge": true,
            "todos": [
                { "id": "2", "content": "", "status": "completed" },
                { "id": "3", "content": "Ship", "status": "pending" },
            ],
        } },
    ]))
    .await;
    assert_eq!(run.finish().await, DoneStatus::Completed);
    assert_eq!(
        run.answers(),
        [
            json!({ "method": "cursor/update_todos", "result": {} }),
            json!({ "method": "cursor/update_todos", "result": {} }),
        ]
    );
    let first = calls(&run.events, "todo_1");
    assert_eq!(
        checklist(first.last().unwrap()),
        [
            ("Set up", TodoStatus::Completed),
            ("Add auth", TodoStatus::InProgress)
        ]
    );
    // A merge carries only what changed; the chip shows the whole list.
    let second = calls(&run.events, "todo_2");
    assert_eq!(
        checklist(second.last().unwrap()),
        [
            ("Set up", TodoStatus::Completed),
            ("Add auth", TodoStatus::Completed),
            ("Ship", TodoStatus::Pending),
        ]
    );
    for id in ["todo_1", "todo_2"] {
        assert!(
            matches!(run.events.iter().rfind(|event| matches!(
                event,
                AgentEvent::ToolCall { id: i, .. } | AgentEvent::ToolResult { id: i, .. } if i == id
            )), Some(AgentEvent::ToolResult { is_error: false, .. })),
            "{id} is left closed"
        );
    }
}

#[tokio::test]
async fn cursor_ext_task_and_generate_image_show_their_results_and_are_answered() {
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("cat.png");
    let bytes = b"\x89PNG\r\n\x1a\nnot really a cat";
    std::fs::write(&png, bytes).unwrap();
    let mut run = Run::cursor(json!([
        tool_call("task_1", "Task: Scan crates", json!({
            "_toolName": "task", "description": "Scan crates",
            "prompt": "List every crate", "subagentType": "explore",
        })),
        completed("task_1"),
        { "request": "cursor/task", "params": {
            "toolCallId": "task_1", "description": "Scan crates", "prompt": "List every crate",
            "subagentType": "explore", "model": "composer-2.5", "agentId": "agent-7",
            "durationMs": 4200,
        } },
        tool_call("img_1", "Generate Image: A cat...", json!({
            "_toolName": "generateImage", "description": "A cat",
        })),
        completed("img_1"),
        { "request": "cursor/generate_image", "params": {
            "toolCallId": "img_1", "description": "A cat", "filePath": png,
        } },
        // A failed generation names no file: answered, nothing to show.
        { "request": "cursor/generate_image", "params": {
            "toolCallId": "img_2", "description": "A dog",
        } },
        { "text": "done" },
    ]))
    .await;
    assert_eq!(run.finish().await, DoneStatus::Completed);
    assert_eq!(
        run.answers(),
        [
            json!({ "method": "cursor/task", "result": {} }),
            json!({ "method": "cursor/generate_image", "result": {} }),
            json!({ "method": "cursor/generate_image", "result": {} }),
        ]
    );
    assert_eq!(run.texts(), "done", "none of them holds the turn up");

    let task = calls(&run.events, "task_1");
    assert_eq!(task.len(), 2);
    let (ToolCall::Unknown { name: opened, .. }, ToolCall::Unknown { name, input }) =
        (task[0], task[1])
    else {
        panic!("{task:?}");
    };
    assert_eq!(name, opened, "the chip keeps its name");
    let input = input.as_ref().unwrap();
    assert_eq!(input["model"], "composer-2.5");
    assert_eq!(input["agentId"], "agent-7");
    assert_eq!(input["durationMs"], 4200);
    assert_eq!(results(&run.events, "task_1").len(), 2);

    let image = results(&run.events, "img_1");
    let Some(AgentEvent::ToolResult {
        is_error: false,
        image_payloads,
        ..
    }) = image.last()
    else {
        panic!("{image:?}");
    };
    assert_eq!(image_payloads.len(), 1);
    assert_eq!(image_payloads[0].name, "cat.png");
    use base64::Engine as _;
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&image_payloads[0].data_base64)
            .unwrap(),
        bytes
    );
    assert!(calls(&run.events, "img_2").is_empty());
}

#[tokio::test]
async fn cursor_ext_unknown_methods_are_method_not_found() {
    let mut run = Run::cursor(json!([
        { "request": "cursor/list_available_models", "params": {} },
        { "request": "cursor/open_browser", "params": { "toolCallId": "x" } },
        { "text": "done" },
    ]))
    .await;
    assert_eq!(run.finish().await, DoneStatus::Completed);
    let answers = run.answers();
    assert_eq!(answers.len(), 2);
    for (answer, method) in answers
        .iter()
        .zip(["cursor/list_available_models", "cursor/open_browser"])
    {
        assert_eq!(answer["method"], method);
        assert_eq!(answer["error"]["code"], -32601, "{answer}");
        assert!(answer.get("result").is_none(), "{answer}");
    }
    assert!(run.asked.try_recv().is_err());
}

/// Only Cursor's runs speak the extensions: another ACP agent sending the
/// same methods gets method-not-found, and nothing is asked or shown.
#[tokio::test]
async fn cursor_ext_methods_are_cursors_alone() {
    let mut run = Run::start(
        AcpHarness::grok(),
        json!([
            { "request": "cursor/ask_question", "params": { "questions": [mode_question()] } },
            { "request": "cursor/update_todos", "params": {
                "toolCallId": "todo_1", "merge": false,
                "todos": [{ "id": "1", "content": "Step", "status": "pending" }],
            } },
            { "text": "done" },
        ]),
    )
    .await;
    assert_eq!(run.finish().await, DoneStatus::Completed);
    let answers = run.answers();
    assert_eq!(answers.len(), 2);
    for answer in &answers {
        assert_eq!(answer["error"]["code"], -32601, "{answer}");
    }
    assert!(run.asked.try_recv().is_err());
    assert!(calls(&run.events, "todo_1").is_empty());
}
