//! Cursor subagent transcripts over `cursor-agent acp`: the `subagents`
//! capability, and a child session's stream mapped onto
//! [`AgentEvent::Subagent`]. The agent is `fixtures/fake-cursor-subagents.py`,
//! which replays the frames `cursor-agent` 2026.11.22 sends, its `cursor/*`
//! requests about the tool calls of either session among them.

#![cfg(unix)]

use std::path::PathBuf;
use std::time::Duration;

use futures::StreamExt;
use tokio::sync::{mpsc, oneshot};

use zeron_harness::{AcpHarness, CancellationToken, Harness, RunControls, SteerMessage};
use zeron_proto::{
    AccessMode, AgentEvent, DoneStatus, RunRequest, SandboxLevel, TodoStatus, ToolCall,
    UserInputAnswer,
};

fn fixture_path() -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("fake-cursor-subagents.py");
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
    path
}

fn cursor() -> AcpHarness {
    AcpHarness::cursor_agent().with_executable(fixture_path())
}

fn request(prompt: &str) -> RunRequest {
    RunRequest {
        mcp: None,
        prompt: prompt.into(),
        harness: None,
        model: None,
        reasoning: None,
        model_options: serde_json::Map::new(),
        cwd: "/tmp".into(),
        sandbox: SandboxLevel::WorkspaceWrite,
        auto_approve: true,
        access: Default::default(),
        plan: false,
        code_mode: false,
        attachments: Vec::new(),
        worktree: None,
        resume: None,
        env: Default::default(),
        extra_mcp: Vec::new(),
    }
}

fn controls() -> (RunControls, mpsc::Sender<SteerMessage>, CancellationToken) {
    let (steer_tx, steer_rx) = mpsc::channel(8);
    let token = CancellationToken::new();
    let controls = RunControls {
        realtime: None,
        execution_lease: None,
        // Nothing here may be asked of the person: these runs auto-approve.
        request_input: Box::new(move |_| oneshot::channel().1),
        steering: steer_rx,
        interrupt: token.clone(),
        turn: Default::default(),
    };
    (controls, steer_tx, token)
}

/// Every event of a run of `scenario`, to the end of its stream.
async fn run(harness: &AcpHarness, scenario: &str) -> Vec<AgentEvent> {
    let (controls, _steer, _token) = controls();
    let stream = harness
        .run(request(scenario), controls)
        .await
        .expect("run starts");
    tokio::time::timeout(
        Duration::from_secs(15),
        stream.map(|r| r.expect("stream event")).collect::<Vec<_>>(),
    )
    .await
    .expect("run finished in time")
}

/// The run's own text: what the parent chat's reply holds.
fn reply(events: &[AgentEvent]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// The events tagged with the task call `parent`, in order.
fn under<'a>(events: &'a [AgentEvent], parent: &str) -> Vec<&'a AgentEvent> {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::Subagent {
                parent_tool_use_id,
                event,
            } if parent_tool_use_id == parent => Some(event.as_ref()),
            _ => None,
        })
        .collect()
}

fn text_of(events: &[&AgentEvent]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn done_of(events: &[&AgentEvent]) -> Vec<DoneStatus> {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::Done { status, .. } => Some(*status),
            _ => None,
        })
        .collect()
}

/// The run's own `Done`s: one, and the last event of the stream.
fn assert_ends(events: &[AgentEvent], expected: DoneStatus) {
    let dones: Vec<usize> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| matches!(event, AgentEvent::Done { .. }))
        .map(|(index, _)| index)
        .collect();
    assert_eq!(dones, vec![events.len() - 1], "{events:#?}");
    assert!(
        matches!(events.last(), Some(AgentEvent::Done { status, .. }) if *status == expected),
        "{events:#?}"
    );
}

fn position(events: &[AgentEvent], what: impl Fn(&AgentEvent) -> bool) -> usize {
    events
        .iter()
        .position(what)
        .unwrap_or_else(|| panic!("event missing: {events:#?}"))
}

fn is_text(event: &AgentEvent, said: &str) -> bool {
    matches!(event, AgentEvent::TextDelta { text } if text == said)
}

fn is_tagged_done(event: &AgentEvent, parent: &str) -> bool {
    matches!(event, AgentEvent::Subagent { parent_tool_use_id, event }
        if parent_tool_use_id == parent && matches!(event.as_ref(), AgentEvent::Done { .. }))
}

/// The spawn chip a task call became, if it did.
fn spawn_chip<'a>(events: &'a [AgentEvent], task: &str) -> Option<&'a ToolCall> {
    events.iter().rev().find_map(|event| match event {
        AgentEvent::ToolCall { id, call } if id == task && call.is_subagent_spawn() => Some(call),
        _ => None,
    })
}

/// What the chip of tool call `id` is left as: the last call the run's own
/// transcript has for it (a later one replaces the chip).
fn chip<'a>(events: &[&'a AgentEvent], id: &str) -> &'a ToolCall {
    events
        .iter()
        .rev()
        .find_map(|event| match event {
            AgentEvent::ToolCall {
                id: call,
                call: chip,
            } if call == id => Some(chip),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no chip for {id}: {events:#?}"))
}

/// Whether each result of tool call `id` was an error, in order.
fn results(events: &[&AgentEvent], id: &str) -> Vec<bool> {
    events
        .iter()
        .filter_map(|event| match event {
            AgentEvent::ToolResult {
                id: call, is_error, ..
            } if call == id => Some(*is_error),
            _ => None,
        })
        .collect()
}

fn own(events: &[AgentEvent]) -> Vec<&AgentEvent> {
    events.iter().collect()
}

fn input(chip: &ToolCall) -> &serde_json::Value {
    match chip {
        ToolCall::Unknown {
            input: Some(input), ..
        } => input,
        other => panic!("{other:?}"),
    }
}

fn checklist(chip: &ToolCall) -> Vec<(&str, TodoStatus)> {
    match chip {
        ToolCall::Todo { items } => items
            .iter()
            .map(|item| (item.text.as_str(), item.status()))
            .collect(),
        other => panic!("expected a checklist, got {other:?}"),
    }
}

#[tokio::test]
async fn cursor_subagents_capability_is_cursors_alone() {
    let sent = |events: &[AgentEvent]| -> serde_json::Value {
        serde_json::from_str(&reply(events)).expect("the capabilities the agent was sent")
    };
    let capabilities = sent(&run(&cursor(), "capabilities").await);
    assert_eq!(capabilities["subagents"], serde_json::json!({}));
    // Beside the model picker's, which the same `_meta` asks for.
    assert_eq!(
        capabilities["_meta"],
        serde_json::json!({ "parameterizedModelPicker": true, "subagents": {} })
    );

    let grok = AcpHarness::grok().with_executable(fixture_path());
    let capabilities = sent(&run(&grok, "capabilities").await);
    assert!(capabilities.get("subagents").is_none(), "{capabilities}");
    assert!(
        capabilities.pointer("/_meta/subagents").is_none(),
        "{capabilities}"
    );
}

#[tokio::test]
async fn cursor_subagents_foreground_child_streams_under_its_task_call() {
    let events = run(&cursor(), "foreground").await;

    // The parent's reply is its own text and nothing of the child's, and
    // the turn ends once, after the child and the parent's last word.
    assert_eq!(reply(&events), "done");
    assert_ends(&events, DoneStatus::Completed);
    assert!(
        events.iter().any(
            |event| matches!(event, AgentEvent::ReasoningDelta { text } if text == "delegating")
        )
    );

    // The task call is the spawn chip, named for the task and the child's model.
    let chip = spawn_chip(&events, "task-1").expect("the task call became a spawn chip");
    assert!(
        matches!(chip, ToolCall::Unknown { name, .. } if name == "Agent: Read README contents")
    );
    assert_eq!(chip.subagent_model(), Some("composer-2.5"));

    // The child's transcript: its task, thinking, tool call and result, text, end.
    let child = under(&events, "task-1");
    assert!(
        matches!(child[0], AgentEvent::UserMessage { text } if text == "Read README.md"),
        "{child:#?}"
    );
    assert!(matches!(child[1], AgentEvent::ReasoningDelta { text } if text == "looking"));
    assert!(matches!(
        child[2],
        AgentEvent::ToolCall { id, call: ToolCall::ReadFile { .. } } if id == "read-1"
    ));
    assert!(
        child.iter().any(|event| matches!(
            event,
            AgentEvent::ToolResult { id, is_error: false, .. } if id == "read-1"
        )),
        "{child:#?}"
    );
    assert_eq!(text_of(&child), "README says hello");
    assert_eq!(done_of(&child), vec![DoneStatus::Completed]);
    assert!(matches!(child.last(), Some(AgentEvent::Done { .. })));

    // Nothing of the child's reaches the parent untagged.
    assert!(!events.iter().any(|event| matches!(
        event,
        AgentEvent::ToolCall { id, .. } | AgentEvent::ToolResult { id, .. } if id == "read-1"
    )));

    // Chip, then the child, then the task's result, then the parent goes on.
    let chip_at = position(
        &events,
        |event| matches!(event, AgentEvent::ToolCall { id, call } if id == "task-1" && call.is_subagent_spawn()),
    );
    let opened_at = position(&events, |event| {
        matches!(event, AgentEvent::Subagent { .. })
    });
    let ended_at = position(&events, |event| is_tagged_done(event, "task-1"));
    let result_at = position(
        &events,
        |event| matches!(event, AgentEvent::ToolResult { id, is_error: false, .. } if id == "task-1"),
    );
    let reply_at = position(&events, |event| is_text(event, "done"));
    assert!(
        chip_at < opened_at && opened_at < ended_at && ended_at < result_at && result_at < reply_at,
        "{events:#?}"
    );
}

#[tokio::test]
async fn cursor_subagents_running_together_stay_apart() {
    let events = run(&cursor(), "concurrent").await;
    assert_eq!(reply(&events), "both done");
    assert_ends(&events, DoneStatus::Completed);

    let a = under(&events, "task-a");
    let b = under(&events, "task-b");
    assert_eq!(text_of(&a), "a1");
    assert_eq!(text_of(&b), "b1b2b3");
    assert_eq!(done_of(&a), vec![DoneStatus::Completed]);
    assert_eq!(done_of(&b), vec![DoneStatus::Completed]);
    assert!(matches!(a[0], AgentEvent::UserMessage { text } if text == "scan a"));
    assert!(matches!(b[0], AgentEvent::UserMessage { text } if text == "scan b"));
    for (child, shell, other) in [(&a, "shell-a", "shell-b"), (&b, "shell-b", "shell-a")] {
        let ids: Vec<&str> = child
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ToolCall { id, .. } | AgentEvent::ToolResult { id, .. } => {
                    Some(id.as_str())
                }
                _ => None,
            })
            .collect();
        assert!(ids.contains(&shell) && !ids.contains(&other), "{ids:?}");
    }
    assert!(spawn_chip(&events, "task-a").is_some());
    assert!(spawn_chip(&events, "task-b").is_some());
    // B was still streaming after A ended.
    let a_ended = position(&events, |event| is_tagged_done(event, "task-a"));
    let b_ended = position(&events, |event| is_tagged_done(event, "task-b"));
    assert!(a_ended < b_ended);
}

#[tokio::test]
async fn cursor_subagents_permission_requests_are_answered() {
    let events = run(&cursor(), "permissions").await;
    assert_ends(&events, DoneStatus::Completed);
    // The agent reports what each request was answered: the child's own
    // (under its session id) and one of its tools' (under the parent's).
    // Once each: an "always" lands in the CLI's own allowlist for good.
    assert_eq!(
        text_of(&under(&events, "task-1")),
        "fetch selected:allow-once; shell selected:allow-once; write selected:allow-once"
    );
    assert_eq!(reply(&events), "done");
}

/// In Auto-accept edits a subagent's requests are asked of the person like
/// the run's own, whichever session they come under: the write goes ahead,
/// the fetch and the command wait for a yes or a no.
#[tokio::test]
async fn cursor_subagents_permission_requests_are_asked_in_auto_accept_edits() {
    for (answer, outcome) in [("Yes", "allow-once"), ("No", "reject-once")] {
        // (A config directory of its own: what the CLI asks follows its
        // `cli-config.json`, and the person's is not this test's to read.)
        let dir = tempfile::tempdir().unwrap();
        let harness = cursor().with_sessions_root(dir.path().join("acp-sessions"));
        let (steer_tx, steer_rx) = mpsc::channel::<SteerMessage>(8);
        let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = asked.clone();
        let controls = RunControls {
            realtime: None,
            execution_lease: None,
            request_input: Box::new(move |questions| {
                let (tx, rx) = oneshot::channel();
                record
                    .lock()
                    .unwrap()
                    .extend(questions.iter().map(|q| q.question.clone()));
                let _ = tx.send(
                    questions
                        .iter()
                        .map(|q| UserInputAnswer {
                            question_id: q.id.clone(),
                            labels: vec![answer.into()],
                        })
                        .collect(),
                );
                rx
            }),
            steering: steer_rx,
            interrupt: CancellationToken::new(),
            turn: Default::default(),
        };
        let request = RunRequest {
            auto_approve: false,
            access: AccessMode::AutoAcceptEdits,
            ..request("permissions")
        };
        let stream = harness.run(request, controls).await.expect("run starts");
        let events = tokio::time::timeout(
            Duration::from_secs(15),
            stream.map(|r| r.expect("stream event")).collect::<Vec<_>>(),
        )
        .await
        .expect("run finished in time");
        drop(steer_tx);
        assert_ends(&events, DoneStatus::Completed);
        assert_eq!(
            text_of(&under(&events, "task-1")),
            format!(
                "fetch selected:{outcome}; shell selected:{outcome}; write selected:allow-once"
            ),
            "{answer}"
        );
        assert_eq!(
            *asked.lock().unwrap(),
            [
                "Cursor wants to use Allow web fetch?. Allow it?",
                "Cursor wants to run `ls`. Allow it?",
            ],
            "{answer}"
        );
    }
}

/// `cursor/task` follows every finished task call. For one whose subagent
/// streamed, it adds to the spawn chip and leaves it one: still `Agent: …`
/// with the child's model, and the task's own result still its last.
#[tokio::test]
async fn cursor_subagents_task_request_adds_to_the_spawn_chip_and_keeps_it_one() {
    let events = run(&cursor(), "foreground").await;
    assert_ends(&events, DoneStatus::Completed);
    // One turn held all three: the spawn, the child's transcript, and the
    // request after the task's result.
    assert_eq!(text_of(&under(&events, "task-1")), "README says hello");
    let result_at = position(
        &events,
        |event| matches!(event, AgentEvent::ToolResult { id, .. } if id == "task-1"),
    );
    let refreshed: Vec<&AgentEvent> = events[result_at..].iter().collect();
    let after = chip(&refreshed, "task-1");
    assert!(after.is_subagent_spawn(), "{after:?}");
    assert!(
        matches!(after, ToolCall::Unknown { name, .. } if name == "Agent: Read README contents")
    );
    assert_eq!(after.subagent_model(), Some("composer-2.5"));
    let said = input(after);
    assert_eq!(said["subagent_type"], "explore");
    assert_eq!(said["agentId"], "child-1");
    assert_eq!(said["durationMs"], 9920);
    assert_eq!(said["prompt"], "Read README.md");
    assert_eq!(results(&own(&events), "task-1"), [false], "closed once");

    // A background task's request comes while its child still streams.
    let events = run(&cursor(), "background").await;
    let after = chip(&own(&events), "task-1");
    assert!(after.is_subagent_spawn(), "{after:?}");
    assert_eq!(input(after)["durationMs"], 37);
    assert_eq!(
        done_of(&under(&events, "task-1")),
        vec![DoneStatus::Completed]
    );

    // A failed task stays failed: the request does not close it again.
    let events = run(&cursor(), "endings").await;
    for task in ["task-f", "task-c", "task-d"] {
        assert!(chip(&own(&events), task).is_subagent_spawn(), "{task}");
        assert_eq!(results(&own(&events), task), [true], "{task}");
    }
}

/// A subagent's own task call is a chip of its transcript, and so is what
/// `cursor/task` says of it: nothing of it lands in the chat's own.
#[tokio::test]
async fn cursor_subagents_task_request_for_a_subagents_task_stays_in_its_transcript() {
    let events = run(&cursor(), "nested").await;
    assert_ends(&events, DoneStatus::Completed);
    assert!(
        !events.iter().any(|event| matches!(
            event,
            AgentEvent::ToolCall { id, .. } | AgentEvent::ToolResult { id, .. } if id == "task-2"
        )),
        "{events:#?}"
    );
    let outer = under(&events, "task-1");
    let inner = chip(&outer, "task-2");
    assert!(
        matches!(inner, ToolCall::Unknown { name, .. } if name == "Agent: Inner"),
        "{inner:?}"
    );
    assert_eq!(input(inner)["agentId"], "grandchild-1");
    assert_eq!(input(inner)["durationMs"], 5);
    assert_eq!(results(&outer, "task-2"), [false]);
    // The outer task's own request still lands on the chat's chip.
    assert_eq!(input(chip(&own(&events), "task-1"))["agentId"], "child-1");
}

/// A subagent's `cursor/update_todos` is about its own list: shown in its
/// transcript, and merged into its list and not the chat's.
#[tokio::test]
async fn cursor_subagents_todo_requests_keep_to_the_session_that_made_them() {
    let events = run(&cursor(), "extensions").await;
    assert_eq!(reply(&events), "done");
    assert_ends(&events, DoneStatus::Completed);

    let child = under(&events, "task-1");
    assert_eq!(
        checklist(chip(&child, "todo-c1")),
        [
            ("Child sweeps", TodoStatus::InProgress),
            ("Child mops", TodoStatus::Pending),
        ]
    );
    // Its merge changed its own first item, not the chat's.
    assert_eq!(
        checklist(chip(&child, "todo-c2")),
        [
            ("Child sweeps", TodoStatus::Completed),
            ("Child mops", TodoStatus::Pending),
        ]
    );
    assert_eq!(done_of(&child), vec![DoneStatus::Completed]);

    let chat = own(&events);
    assert_eq!(
        checklist(chip(&chat, "todo-p1")),
        [("Parent plans", TodoStatus::InProgress)]
    );
    assert_eq!(
        checklist(chip(&chat, "todo-p2")),
        [
            ("Parent plans", TodoStatus::Completed),
            ("Parent ships", TodoStatus::Pending),
        ]
    );
    // None of the child's chips is one of the chat's.
    assert!(
        !events.iter().any(|event| matches!(
            event,
            AgentEvent::ToolCall { id, .. } | AgentEvent::ToolResult { id, .. }
                if id.starts_with("todo-c")
        )),
        "{events:#?}"
    );
}

#[tokio::test]
async fn cursor_subagents_in_the_background_outlive_their_task_call() {
    let events = run(&cursor(), "background").await;
    assert_eq!(reply(&events), "startedall done");
    assert_ends(&events, DoneStatus::Completed);

    let child = under(&events, "task-1");
    assert_eq!(text_of(&child), "working");
    assert_eq!(done_of(&child), vec![DoneStatus::Completed]);

    let result_at = position(
        &events,
        |event| matches!(event, AgentEvent::ToolResult { id, is_error: false, .. } if id == "task-1"),
    );
    let started_at = position(&events, |event| is_text(event, "started"));
    let working_at = position(
        &events,
        |event| matches!(event, AgentEvent::Subagent { event, .. } if is_text(event, "working")),
    );
    let ended_at = position(&events, |event| is_tagged_done(event, "task-1"));
    let woken_at = position(&events, |event| is_text(event, "all done"));
    assert!(
        result_at < started_at
            && started_at < working_at
            && working_at < ended_at
            && ended_at < woken_at,
        "{events:#?}"
    );
    // The chip stayed a spawn chip: its call was over before the child spoke.
    assert!(spawn_chip(&events, "task-1").is_some());
}

#[tokio::test]
async fn cursor_subagents_that_fail_or_are_cancelled_end_that_way() {
    let events = run(&cursor(), "endings").await;
    assert_eq!(reply(&events), "all three ended");
    assert_ends(&events, DoneStatus::Completed);

    let failed = under(&events, "task-f");
    assert_eq!(done_of(&failed), vec![DoneStatus::Errored]);
    // A frame after the end does not reopen the transcript.
    assert_eq!(text_of(&failed), "trying");
    assert!(matches!(failed.last(), Some(AgentEvent::Done { .. })));
    assert_eq!(
        done_of(&under(&events, "task-c")),
        vec![DoneStatus::Interrupted]
    );
    assert_eq!(
        done_of(&under(&events, "task-d")),
        vec![DoneStatus::Interrupted]
    );
    // The failed task's chip says why.
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::ToolResult { id, is_error: true, output: Some(output), .. }
            if id == "task-f" && output == "the subagent gave up"
    )));
}

#[tokio::test]
async fn cursor_subagents_of_subagents_are_tagged_per_level() {
    let events = run(&cursor(), "nested").await;
    assert_eq!(reply(&events), "done");
    assert_ends(&events, DoneStatus::Completed);

    let outer = under(&events, "task-1");
    assert_eq!(text_of(&outer), "outer startsouter ends");
    assert_eq!(done_of(&outer), vec![DoneStatus::Completed]);
    // The inner spawn is a chip in the outer transcript…
    assert!(outer.iter().any(|event| matches!(
        event,
        AgentEvent::ToolCall { id, call } if id == "task-2" && call.is_subagent_spawn()
    )));
    // …and the inner transcript sits one level further in.
    let inner: Vec<&AgentEvent> = outer
        .iter()
        .filter_map(|event| match event {
            AgentEvent::Subagent {
                parent_tool_use_id,
                event,
            } if parent_tool_use_id == "task-2" => Some(event.as_ref()),
            _ => None,
        })
        .collect();
    assert!(matches!(inner[0], AgentEvent::UserMessage { text } if text == "inner job"));
    assert_eq!(text_of(&inner), "inner works");
    assert_eq!(done_of(&inner), vec![DoneStatus::Completed]);
    // No chip of the chat's own is tagged with the inner task call.
    assert!(under(&events, "task-2").is_empty());
}

#[tokio::test]
async fn cursor_subagents_left_running_end_with_the_agent() {
    let events = run(&cursor(), "vanish").await;
    assert_ends(&events, DoneStatus::Errored);
    let child = under(&events, "task-1");
    assert_eq!(text_of(&child), "working");
    assert_eq!(done_of(&child), vec![DoneStatus::Errored]);
}

#[tokio::test]
async fn cursor_subagents_cancelled_by_an_interrupt_end_interrupted() {
    let (controls, _steer, token) = controls();
    let stream = cursor()
        .run(request("cancelled"), controls)
        .await
        .expect("run starts");
    let events = tokio::time::timeout(Duration::from_secs(15), async move {
        let mut events = Vec::new();
        let mut stream = stream;
        while let Some(event) = stream.next().await {
            let event = event.expect("stream event");
            if matches!(&event, AgentEvent::Subagent { event, .. } if is_text(event, "working")) {
                token.cancel();
            }
            events.push(event);
        }
        events
    })
    .await
    .expect("run finished in time");
    assert_ends(&events, DoneStatus::Interrupted);
    assert_eq!(
        done_of(&under(&events, "task-1")),
        vec![DoneStatus::Interrupted]
    );
}

/// The same against the installed `cursor-agent` (signed in, on PATH or
/// `CURSOR_EXECUTABLE`): one real turn that delegates to one subagent.
/// cargo test -p zeron-harness --test cursor_subagents -- --ignored --nocapture
#[tokio::test]
#[ignore = "runs a real cursor-agent turn"]
async fn cursor_subagents_live_against_the_installed_cli() {
    let cwd = tempfile::tempdir().unwrap();
    std::fs::write(cwd.path().join("README.md"), "hello\n").unwrap();
    let mut request = request(
        "Use the Task tool once to launch a single explore subagent (foreground, not \
         background) with the prompt: 'Read README.md in the workspace and reply with its \
         contents.' After it returns, reply with exactly: done",
    );
    request.cwd = cwd.path().display().to_string();
    let (controls, steer, _token) = controls();
    let mut stream = AcpHarness::cursor_agent()
        .run(request, controls)
        .await
        .expect("cursor-agent starts");
    let events = tokio::time::timeout(Duration::from_secs(240), async {
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            let event = event.expect("stream event");
            let done = matches!(event, AgentEvent::Done { .. });
            events.push(event);
            if done {
                break;
            }
        }
        events
    })
    .await
    .expect("the turn ended in time");
    drop((stream, steer));
    for event in &events {
        eprintln!("{event:?}");
    }

    assert_ends(&events, DoneStatus::Completed);
    assert!(reply(&events).trim_end().ends_with("done"), "{events:#?}");
    let (task, chip) = events
        .iter()
        .find_map(|event| match event {
            AgentEvent::ToolCall { id, call } if call.is_subagent_spawn() => Some((id, call)),
            _ => None,
        })
        .expect("a task call became a spawn chip");
    assert!(chip.subagent_model().is_some(), "{chip:?}");
    let child = under(&events, task);
    assert!(
        matches!(child[0], AgentEvent::UserMessage { .. }),
        "{child:#?}"
    );
    assert!(text_of(&child).contains("hello"), "{child:#?}");
    assert!(
        child
            .iter()
            .any(|event| matches!(event, AgentEvent::ToolCall { .. })),
        "{child:#?}"
    );
    assert_eq!(done_of(&child), vec![DoneStatus::Completed]);
}
