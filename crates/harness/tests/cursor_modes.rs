//! `cursor-agent acp`'s access modes, plan mode and per-tool permissions
//! against a stand-in CLI (`cursor_fixture`) that asks as the real one does
//! (2026.11.22): `session/request_permission` with `allow-once`,
//! `allow-always` and `reject-once` for a write outside the workspace, a
//! shell command and an MCP tool, and `agent`, `plan` and `ask` as its
//! `mode` config option.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use zeron_harness::{AcpHarness, CancellationToken, Harness, RunControls, SteerMessage};
use zeron_proto::{AccessMode, AgentEvent, DoneStatus, RunRequest, SandboxLevel, UserInputAnswer};

const SESSION: &str = "6112710f-3399-42c0-a355-3170f93805db";

/// The stand-in CLI. Every request lands in `dir/requests` (one JSON line
/// each). Its session mode is kept in `dir/mode` (so a loaded session is in
/// the mode it was left in); `dir/no-plan` makes it a CLI without a plan
/// mode and `dir/reject-mode` one that refuses a mode change. Each prompt
/// answers `mode=<mode>`; a prompt saying "permissions" first asks for a
/// write outside the workspace, a shell command and an MCP tool, and adds
/// what each was answered (`write=allow-once …`).
fn cursor_fixture(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("cursor-agent");
    std::fs::write(
        &path,
        r#"#!/usr/bin/env python3
import json, pathlib, sys
root = pathlib.Path(__file__).parent
SID = '6112710f-3399-42c0-a355-3170f93805db'

def offered():
    return ['agent', 'ask'] if (root / 'no-plan').exists() else ['agent', 'plan', 'ask']

def mode():
    saved = root / 'mode'
    return saved.read_text() if saved.exists() else 'agent'

def config():
    return [{'id': 'mode', 'name': 'Mode', 'category': 'mode', 'type': 'select', 'currentValue': mode(),
             'options': [{'value': m, 'name': m} for m in offered()]}]

def emit(frame):
    print(json.dumps(dict(jsonrpc='2.0', **frame)), flush=True)

def update(update):
    emit({'method': 'session/update', 'params': {'sessionId': SID, 'update': update}})

OPTIONS = [{'optionId': 'allow-once', 'name': 'Allow once', 'kind': 'allow_once'},
           {'optionId': 'allow-always', 'name': 'Allow always', 'kind': 'allow_always'},
           {'optionId': 'reject-once', 'name': 'Reject', 'kind': 'reject_once'}]
ASKS = [
    ('write', {'toolCallId': 'tool_w', 'title': 'Write /elsewhere/notes.md', 'kind': 'edit', 'status': 'pending',
               'content': [{'type': 'diff', 'path': '/elsewhere/notes.md', 'oldText': None, 'newText': 'hi\n'}]}),
    ('shell', {'toolCallId': 'tool_s', 'title': '`cargo test`', 'kind': 'execute', 'status': 'pending'}),
    ('mcp', {'toolCallId': 'tool_m', 'title': 'linear: save_issue', 'kind': 'other', 'status': 'pending',
             'content': [{'type': 'content', 'content': {'type': 'text', 'text': '{"title": "x"}'}}]}),
]

def ask(name, tool):
    emit({'id': 'perm-' + name, 'method': 'session/request_permission',
          'params': {'sessionId': SID, 'toolCall': tool, 'options': OPTIONS}})
    for line in sys.stdin:
        answer = json.loads(line)
        if answer.get('id') == 'perm-' + name and 'method' not in answer:
            outcome = answer['result']['outcome']
            return outcome.get('optionId', outcome['outcome'])
    sys.exit(1)

def refuse(req, message):
    emit({'id': req['id'], 'error': {'code': -32602, 'message': message}})

for line in sys.stdin:
    req = json.loads(line)
    if 'id' not in req or 'method' not in req: continue
    with (root / 'requests').open('a') as log: log.write(json.dumps(req) + '\n')
    method, p = req['method'], req.get('params') or {}
    result = {}
    if method == 'initialize':
        result = {'protocolVersion': 1, 'agentCapabilities': {'loadSession': True}}
    elif method == 'cursor/list_available_models':
        emit({'id': req['id'], 'error': {'code': -32601, 'message': 'Method not found'}})
        continue
    elif method in ('session/new', 'session/load'):
        result = {'sessionId': SID, 'configOptions': config()}
    elif method == 'session/set_config_option':
        if p['configId'] != 'mode' or p['value'] not in offered() or (root / 'reject-mode').exists():
            refuse(req, 'Invalid config option value')
            continue
        (root / 'mode').write_text(p['value'])
        update({'sessionUpdate': 'current_mode_update', 'currentModeId': p['value']})
        result = {'configOptions': config()}
    elif method == 'session/prompt':
        text = ''.join(block.get('text', '') for block in p['prompt'])
        answers = [name + '=' + ask(name, tool) for name, tool in ASKS] if 'permissions' in text else []
        update({'sessionUpdate': 'agent_message_chunk',
                'content': {'type': 'text', 'text': ' '.join(['mode=' + mode()] + answers)}})
        result = {'stopReason': 'end_turn'}
    emit({'id': req['id'], 'result': result})
"#,
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// The harness on the stand-in CLI, its config directory `dir` (where a
/// `cli-config.json` is the CLI's own).
fn harness(dir: &Path) -> AcpHarness {
    AcpHarness::cursor_agent()
        .with_executable(cursor_fixture(dir))
        .with_sessions_root(dir.join("acp-sessions"))
}

/// The `configId=value` pairs the CLI was asked to set, in order.
fn config_sets(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("requests"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|r| r["method"] == "session/set_config_option")
        .map(|r| {
            format!(
                "{}={}",
                r["params"]["configId"].as_str().unwrap(),
                r["params"]["value"].as_str().unwrap()
            )
        })
        .collect()
}

fn request(prompt: &str, access: AccessMode) -> RunRequest {
    RunRequest {
        mcp: None,
        prompt: prompt.into(),
        harness: None,
        model: None,
        reasoning: None,
        model_options: serde_json::Map::new(),
        cwd: "/tmp".into(),
        sandbox: SandboxLevel::WorkspaceWrite,
        auto_approve: false,
        access,
        plan: false,
        code_mode: false,
        attachments: Vec::new(),
        worktree: None,
        resume: None,
        env: Default::default(),
        extra_mcp: Vec::new(),
    }
}

type Asked = Arc<Mutex<Vec<String>>>;

/// Controls whose input bridge answers every question `answer` (`None`
/// closes it unanswered), and the questions it was asked.
fn controls(answer: Option<&'static str>) -> (RunControls, mpsc::Sender<SteerMessage>, Asked) {
    let (steer_tx, steer_rx) = mpsc::channel(8);
    let asked: Asked = Default::default();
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
            if let Some(answer) = answer {
                let _ = tx.send(
                    questions
                        .iter()
                        .map(|q| UserInputAnswer {
                            question_id: q.id.clone(),
                            labels: vec![answer.into()],
                        })
                        .collect(),
                );
            }
            rx
        }),
        steering: steer_rx,
        interrupt: CancellationToken::new(),
        turn: Default::default(),
    };
    (controls, steer_tx, asked)
}

/// What a run ended as: each turn's reply text, or the error it stopped on.
#[derive(Debug, PartialEq)]
enum Ran {
    Replies(Vec<String>),
    Refused(String),
}

/// Runs `req` to its first Done, then each of `steers` (a message bringing
/// that configuration to the live session) to its own; `answer` is what the
/// person says to every question. Returns how it went and what was asked.
async fn run(
    harness: &AcpHarness,
    req: RunRequest,
    steers: Vec<RunRequest>,
    answer: Option<&'static str>,
) -> (Ran, Vec<String>) {
    let (controls, steer, asked) = controls(answer);
    let asked = move || asked.lock().unwrap().clone();
    let mut stream = match harness.run(req, controls).await {
        Ok(stream) => stream,
        Err(error) => return (Ran::Refused(error.to_string()), asked()),
    };
    let mut steers = steers.into_iter();
    let mut replies = Vec::new();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(20), stream.next())
            .await
            .expect("event in time")
            .expect("stream open")
            .expect("stream event");
        match event {
            AgentEvent::TextDelta { text } => replies.push(text),
            AgentEvent::Done {
                status: DoneStatus::Completed,
                ..
            } => match steers.next() {
                Some(next) => steer
                    .send(SteerMessage {
                        config: Some(Box::new(next)),
                        ..SteerMessage::text("again")
                    })
                    .await
                    .unwrap(),
                None => return (Ran::Replies(replies), asked()),
            },
            AgentEvent::Done { error, .. } => {
                return (Ran::Refused(error.unwrap_or_default()), asked());
            }
            _ => {}
        }
    }
}

fn replies(texts: &[&str]) -> Ran {
    Ran::Replies(texts.iter().map(|t| (*t).to_owned()).collect())
}

#[test]
fn cursor_cli_offers_plan_and_the_access_modes_it_can_honor() {
    let cursor = AcpHarness::cursor_agent();
    // Not Supervised: the CLI writes inside the workspace without asking.
    assert_eq!(
        cursor.access_modes(),
        [AccessMode::AutoAcceptEdits, AccessMode::FullAccess]
    );
    assert!(cursor.supports_plan());

    let asking = request("hi", AccessMode::AutoAcceptEdits);
    let full = request("hi", AccessMode::FullAccess);
    // What is asked follows the mode the agent started in: a new one.
    assert!(!cursor.same_runtime(&asking, &full));
    assert!(!cursor.reconfigures_in_place(&asking, &full));
    // Plan is a session mode, set on the live session.
    let plan = RunRequest {
        plan: true,
        ..asking.clone()
    };
    assert!(!cursor.same_runtime(&asking, &plan));
    assert!(cursor.reconfigures_in_place(&asking, &plan));
    // Leaving plan mode drops the mode the chat carried: still in place.
    let mut planned = plan.clone();
    planned.model_options.insert("mode".into(), json!("plan"));
    assert!(cursor.reconfigures_in_place(&planned, &asking));
    // Only Cursor's, and only its mode: another dropped option can't be
    // cleared on a live session.
    assert!(!AcpHarness::grok().reconfigures_in_place(&planned, &asking));
    let mut fast = asking.clone();
    fast.model_options.insert("fast".into(), json!("true"));
    assert!(!cursor.reconfigures_in_place(&fast, &asking));
}

#[tokio::test]
async fn cursor_full_access_allows_each_permission_once_and_never_always() {
    // Full access, and auto-approve whatever the mode says.
    for (access, auto_approve) in [
        (AccessMode::FullAccess, false),
        (AccessMode::AutoAcceptEdits, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut req = request("permissions", access);
        req.auto_approve = auto_approve;
        let (ran, asked) = run(&harness(dir.path()), req, Vec::new(), Some("No")).await;
        // `allow-always` would be written into the CLI's own allowlist.
        assert_eq!(
            ran,
            replies(&["mode=agent write=allow-once shell=allow-once mcp=allow-once"]),
            "{access:?} auto_approve {auto_approve}"
        );
        assert!(asked.is_empty(), "{asked:?}");
        assert!(config_sets(dir.path()).is_empty());
    }
}

#[tokio::test]
async fn cursor_auto_accept_edits_allows_writes_and_asks_before_commands_and_tools() {
    let asks = [
        "Cursor wants to run `cargo test`. Allow it?",
        "Cursor wants to use linear: save_issue. Allow it?",
    ];
    let permissions = || request("permissions", AccessMode::AutoAcceptEdits);

    // No: the write goes ahead unasked, the command and the tool do not.
    let dir = tempfile::tempdir().unwrap();
    let (ran, asked) = run(&harness(dir.path()), permissions(), Vec::new(), Some("No")).await;
    assert_eq!(
        ran,
        replies(&["mode=agent write=allow-once shell=reject-once mcp=reject-once"])
    );
    assert_eq!(asked, asks);

    // Yes allows that one call, never every one like it.
    let dir = tempfile::tempdir().unwrap();
    let (ran, asked) = run(&harness(dir.path()), permissions(), Vec::new(), Some("Yes")).await;
    assert_eq!(
        ran,
        replies(&["mode=agent write=allow-once shell=allow-once mcp=allow-once"])
    );
    assert_eq!(asked, asks);

    // A question closed unanswered is a refusal.
    let dir = tempfile::tempdir().unwrap();
    let (ran, _) = run(&harness(dir.path()), permissions(), Vec::new(), None).await;
    assert_eq!(
        ran,
        replies(&["mode=agent write=allow-once shell=reject-once mcp=reject-once"])
    );
}

#[tokio::test]
async fn cursor_supervised_is_not_honored_and_runs_as_it_always_has() {
    // A chat saved Supervised (no Cursor picker offers it) keeps running in
    // full access, the fallback of every agent without the mode.
    let dir = tempfile::tempdir().unwrap();
    let req = request("permissions", AccessMode::Supervised);
    let (ran, asked) = run(&harness(dir.path()), req, Vec::new(), Some("No")).await;
    assert_eq!(
        ran,
        replies(&["mode=agent write=allow-once shell=allow-once mcp=allow-once"])
    );
    assert!(asked.is_empty(), "{asked:?}");
}

#[tokio::test]
async fn cursor_cli_that_approves_on_its_own_only_runs_in_full_access() {
    for approval_mode in ["unrestricted", "auto-review"] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("cli-config.json"),
            json!({ "version": 1, "approvalMode": approval_mode }).to_string(),
        )
        .unwrap();
        // It would never ask: the run does not start, and says why.
        let asking = request("permissions", AccessMode::AutoAcceptEdits);
        let (ran, asked) = run(&harness(dir.path()), asking, Vec::new(), Some("Yes")).await;
        let Ran::Refused(why) = ran else {
            panic!("{approval_mode}: {ran:?}");
        };
        assert!(
            why.contains(&format!("approvalMode \"{approval_mode}\""))
                && why.contains("Auto-accept edits")
                && why.contains("Full access"),
            "{why}"
        );
        assert!(asked.is_empty(), "{asked:?}");
        assert!(
            !dir.path().join("requests").exists(),
            "no CLI was started"
        );
        // Full access asks nothing of it, so it runs.
        let full = request("hi", AccessMode::FullAccess);
        let (ran, _) = run(&harness(dir.path()), full, Vec::new(), None).await;
        assert_eq!(ran, replies(&["mode=agent"]), "{approval_mode}");
    }

    // The CLI's asking mode, and a config that names none (its default).
    for config in [json!({ "approvalMode": "allowlist" }), json!({})] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("cli-config.json"), config.to_string()).unwrap();
        let asking = request("hi", AccessMode::AutoAcceptEdits);
        let (ran, _) = run(&harness(dir.path()), asking, Vec::new(), None).await;
        assert_eq!(ran, replies(&["mode=agent"]), "{config}");
    }
}

#[tokio::test]
async fn cursor_plan_runs_in_plan_mode_and_leaves_it_on_the_live_session() {
    let dir = tempfile::tempdir().unwrap();
    let agent = request("hi", AccessMode::FullAccess);
    let plan = RunRequest {
        plan: true,
        ..agent.clone()
    };
    // The engine mirrors the mode the CLI reports onto the chat: a plan
    // run's stays there when Plan is turned off, and is no say against it.
    let mut left_over = agent.clone();
    left_over
        .model_options
        .insert("mode".into(), json!("plan"));

    let harness = harness(dir.path());
    let steers = vec![plan.clone(), left_over.clone(), plan.clone(), agent.clone()];
    let (ran, _) = run(&harness, plan.clone(), steers, None).await;
    assert_eq!(
        ran,
        replies(&["mode=plan", "mode=plan", "mode=agent", "mode=plan", "mode=agent"])
    );
    // Set only when the session is in another mode.
    assert_eq!(
        config_sets(dir.path()),
        ["mode=plan", "mode=agent", "mode=plan", "mode=agent"]
    );
}

#[tokio::test]
async fn cursor_resumed_session_takes_the_runs_mode_not_the_one_it_was_left_in() {
    let dir = tempfile::tempdir().unwrap();
    let harness = harness(dir.path());
    let resumed = |plan: bool| RunRequest {
        plan,
        resume: Some(SESSION.into()),
        ..request("hi", AccessMode::FullAccess)
    };

    // Left in plan (the app closed mid-plan), resumed to build.
    std::fs::write(dir.path().join("mode"), "plan").unwrap();
    let (ran, _) = run(&harness, resumed(false), Vec::new(), None).await;
    assert_eq!(ran, replies(&["mode=agent"]));
    // Left in agent, resumed to plan.
    let (ran, _) = run(&harness, resumed(true), Vec::new(), None).await;
    assert_eq!(ran, replies(&["mode=plan"]));
    // Already in plan: nothing to set.
    let (ran, _) = run(&harness, resumed(true), Vec::new(), None).await;
    assert_eq!(ran, replies(&["mode=plan"]));
    assert_eq!(config_sets(dir.path()), ["mode=agent", "mode=plan"]);
}

#[tokio::test]
async fn cursor_ask_mode_a_chat_carries_stands_until_plan_is_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    let mut ask = request("hi", AccessMode::FullAccess);
    ask.model_options.insert("mode".into(), json!("ask"));
    let plan = RunRequest {
        plan: true,
        ..ask.clone()
    };
    // A mode the CLI does not offer is not one to keep.
    let mut unknown = request("hi", AccessMode::FullAccess);
    unknown
        .model_options
        .insert("mode".into(), json!("debug"));
    let (ran, _) = run(
        &harness(dir.path()),
        ask.clone(),
        vec![plan, ask, unknown],
        None,
    )
    .await;
    assert_eq!(
        ran,
        replies(&["mode=ask", "mode=plan", "mode=ask", "mode=agent"])
    );
}

#[tokio::test]
async fn cursor_plan_run_never_starts_outside_plan_mode() {
    let plan = RunRequest {
        plan: true,
        ..request("hi", AccessMode::FullAccess)
    };
    // In `agent` it would make the changes it was asked to plan.
    for (marker, why) in [
        ("no-plan", "offers no plan mode"),
        ("reject-mode", "rejected session mode plan"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(marker), "").unwrap();
        let (ran, _) = run(&harness(dir.path()), plan.clone(), Vec::new(), None).await;
        let Ran::Refused(error) = ran else {
            panic!("{marker}: {ran:?}");
        };
        assert!(error.contains(why), "{marker}: {error}");
        let prompted = std::fs::read_to_string(dir.path().join("requests")).unwrap();
        assert!(!prompted.contains("session/prompt"), "{marker}");
    }
    // A CLI without plan mode still runs everything else.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("no-plan"), "").unwrap();
    let agent = request("hi", AccessMode::FullAccess);
    let (ran, _) = run(&harness(dir.path()), agent, Vec::new(), None).await;
    assert_eq!(ran, replies(&["mode=agent"]));
}
