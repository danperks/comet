//! `cursor-agent acp`'s parameterized model picker against a stand-in CLI
//! (`cursor_fixture`): discovery through `cursor/list_available_models`, and
//! a run's model, effort and model options selected model first.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::StreamExt;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use zeron_harness::{AcpHarness, CancellationToken, Harness, RunControls, SteerMessage};
use zeron_proto::{
    AgentEvent, DoneStatus, ReasoningLevel, RunRequest, SandboxLevel, UserInputAnswer,
};

/// A CLI with the parameterized picker. Every request lands in
/// `dir/requests` (one JSON line each); `dir/old` makes it a CLI without
/// `cursor/list_available_models`; each prompt writes the model and
/// parameters it ran with to `dir/prompted`. A model switch restores that
/// model's saved parameters (`SAVED`), which differ from its defaults, as
/// the real CLI's do.
fn cursor_fixture(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("cursor-agent");
    std::fs::write(
        &path,
        r#"#!/usr/bin/env python3
import json, os, pathlib, sys
root = pathlib.Path(__file__).parent
with (root / 'api_keys').open('a') as env_log:
    env_log.write(json.dumps(os.environ.get('CURSOR_API_KEY')) + '\n')

def sel(id, category, values, current):
    return {'id': id, 'name': id.title(), 'category': category, 'type': 'select',
            'currentValue': current, 'options': [{'value': v, 'name': v} for v in values]}

ONOFF = ['false', 'true']
PARAMS = {
    'claude-opus-4-7': [('thinking', 'thought_level', ONOFF), ('context', 'model_config', ['300k', '1m']),
                        ('effort', 'thought_level', ['low', 'medium', 'high', 'xhigh', 'max']),
                        ('fast', 'model_config', ONOFF)],
    'gpt-5.5': [('context', 'model_config', ['272k', '1m']),
                ('reasoning', 'thought_level', ['none', 'low', 'medium', 'high', 'extra-high']),
                ('fast', 'model_config', ONOFF)],
    'gemini-4-neon': [('context', 'model_config', ['300k', '1m']),
                      ('reasoning_effort', 'thought_level', ['low', 'medium', 'high', 'xhigh'])],
    'composer-2.5': [('fast', 'model_config', ONOFF)],
}
DEFAULTS = {
    'claude-opus-4-7': {'thinking': 'true', 'context': '300k', 'effort': 'xhigh', 'fast': 'false'},
    'gpt-5.5': {'context': '272k', 'reasoning': 'medium', 'fast': 'false'},
    'gemini-4-neon': {'context': '300k', 'reasoning_effort': 'high'},
    'composer-2.5': {'fast': 'true'},
}
SAVED = {
    'claude-opus-4-7': {'thinking': 'true', 'context': '1m', 'effort': 'max', 'fast': 'true'},
    'gpt-5.5': {'context': '1m', 'reasoning': 'extra-high', 'fast': 'true'},
    'gemini-4-neon': {'context': '1m', 'reasoning_effort': 'low'},
    'composer-2.5': {'fast': 'false'},
}
current = 'claude-opus-4-7'
params = dict(SAVED[current])

def options(model, values):
    return [sel(id, cat, vals, values[id]) for id, cat, vals in PARAMS[model]]

def config():
    model = sel('model', 'model', list(PARAMS), current)
    mode = sel('mode', 'mode', ['agent', 'plan', 'ask'], 'agent')
    return [mode, model] + options(current, params)

def emit(frame):
    print(json.dumps(dict(jsonrpc='2.0', **frame)), flush=True)

for line in sys.stdin:
    req = json.loads(line)
    if 'id' not in req or 'method' not in req: continue
    with (root / 'requests').open('a') as log: log.write(json.dumps(req) + '\n')
    method, p = req['method'], req.get('params') or {}
    result = {}
    if method == 'initialize':
        result = {'protocolVersion': 1, 'agentCapabilities': {}}
    elif method == 'cursor/list_available_models':
        if (root / 'old').exists():
            emit({'id': req['id'], 'error': {'code': -32601, 'message': 'Method not found'}})
            continue
        result = {'models': [{'value': m, 'name': m.upper(), 'configOptions': options(m, DEFAULTS[m])} for m in PARAMS]}
    elif method in ('session/new', 'session/load'):
        result = {'sessionId': 's-1', 'configOptions': config()}
    elif method == 'session/set_config_option':
        id, value = p['configId'], p['value']
        if id == 'model':
            if value not in PARAMS:
                emit({'id': req['id'], 'error': {'code': -32602, 'message': 'Invalid model value: ' + value}})
                continue
            current, params = value, dict(SAVED[value])
        elif id in params and any(v == value for i, _, vals in PARAMS[current] if i == id for v in vals):
            params[id] = value
        else:
            emit({'id': req['id'], 'error': {'code': -32602, 'message': 'Unknown model config option: ' + id}})
            continue
        result = {'configOptions': config()}
    elif method == 'session/prompt':
        with (root / 'prompted').open('a') as out: out.write(json.dumps({'model': current, **params}) + '\n')
        emit({'method': 'session/update', 'params': {'sessionId': 's-1', 'update': {
            'sessionUpdate': 'agent_message_chunk', 'content': {'type': 'text', 'text': 'ok'}}}})
        result = {'stopReason': 'end_turn'}
    emit({'id': req['id'], 'result': result})
"#,
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn harness(dir: &Path) -> AcpHarness {
    AcpHarness::cursor_agent()
        .with_executable(cursor_fixture(dir))
        .with_sessions_root(dir.join("acp-sessions"))
}

fn requests(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(dir.join("requests"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// The `configId=value` pairs the run set, in order.
fn config_sets(dir: &Path) -> Vec<String> {
    requests(dir)
        .iter()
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

fn prompted(dir: &Path) -> Vec<Value> {
    std::fs::read_to_string(dir.join("prompted"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn seen_api_keys(dir: &Path) -> Vec<Option<String>> {
    std::fs::read_to_string(dir.join("api_keys"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn write_sdk_auth(home: &Path, contents: &str) {
    let path = home.join(".cursor").join("sdk").join("auth.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

fn request(model: &str) -> RunRequest {
    RunRequest {
        mcp: None,
        prompt: "hi".into(),
        harness: None,
        model: Some(model.into()),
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
        request_input: Box::new(move |questions| {
            let (tx, rx) = oneshot::channel();
            let answers: Vec<UserInputAnswer> = questions
                .iter()
                .map(|q| UserInputAnswer {
                    question_id: q.id.clone(),
                    labels: vec!["Yes".into()],
                })
                .collect();
            let _ = tx.send(answers);
            rx
        }),
        steering: steer_rx,
        interrupt: token.clone(),
        turn: Default::default(),
    };
    (controls, steer_tx, token)
}

/// Runs `req` to its first Done, then each steer in turn to its own.
async fn run(harness: &AcpHarness, req: RunRequest, steers: Vec<RunRequest>) {
    let (controls, steer, _token) = controls();
    let mut stream = harness.run(req, controls).await.expect("run starts");
    let mut steers = steers.into_iter();
    loop {
        let event = tokio::time::timeout(Duration::from_secs(10), stream.next())
            .await
            .expect("event in time")
            .expect("stream open")
            .expect("stream event");
        if let AgentEvent::Done { status, error, .. } = event {
            assert_eq!(status, DoneStatus::Completed, "{error:?}");
            match steers.next() {
                Some(next) => steer
                    .send(SteerMessage {
                        config: Some(Box::new(next)),
                        ..SteerMessage::text("again")
                    })
                    .await
                    .unwrap(),
                None => break,
            }
        }
    }
}

/// The installed `cursor-agent` (signed in): its models come parameterized,
/// with ladders and options, and no session is opened for them.
#[tokio::test]
#[ignore = "drives the real cursor-agent CLI"]
async fn live_cursor_agent_lists_parameterized_models() {
    let models = AcpHarness::cursor_agent()
        .model_catalog(true)
        .await
        .unwrap()
        .models;
    assert!(models.len() > 3, "{models:?}");
    assert!(models.iter().all(|m| !m.id.contains('[')), "{models:?}");
    assert!(models.iter().any(|m| m.reasoning_levels.len() > 2));
    assert!(
        models
            .iter()
            .any(|m| m.options.iter().any(|o| o.id == "fast"))
    );
    assert!(
        models
            .iter()
            .any(|m| m.options.iter().any(|o| o.id == "context"))
    );
    for m in models
        .iter()
        .filter(|m| !m.reasoning_levels.is_empty() || !m.options.is_empty())
    {
        let options: Vec<String> = m
            .options
            .iter()
            .map(|o| format!("{}={}", o.id, o.default_choice))
            .collect();
        println!("{} {:?} {options:?}", m.id, m.reasoning_levels);
    }
}

#[tokio::test]
async fn cursor_discovery_lists_every_models_parameters_without_a_session() {
    let dir = tempfile::tempdir().unwrap();
    let models = harness(dir.path())
        .model_catalog(true)
        .await
        .unwrap()
        .models;
    let requests = requests(dir.path());
    assert_eq!(
        requests[0]["params"]["clientCapabilities"]["_meta"]["parameterizedModelPicker"],
        json!(true)
    );
    let methods: Vec<&str> = requests
        .iter()
        .map(|r| r["method"].as_str().unwrap())
        .collect();
    assert_eq!(methods, ["initialize", "cursor/list_available_models"]);

    let model = |id: &str| models.iter().find(|m| m.id == id).unwrap();
    let option_ids =
        |id: &str| -> Vec<String> { model(id).options.iter().map(|o| o.id.clone()).collect() };
    use ReasoningLevel::*;
    // Thinking and effort, both `thought_level` on the wire: the effort is
    // the ladder, thinking an option.
    let opus = model("claude-opus-4-7");
    assert_eq!(opus.label, "CLAUDE-OPUS-4-7");
    assert_eq!(opus.reasoning_levels, [Low, Medium, High, XHigh, Max]);
    assert_eq!(
        option_ids("claude-opus-4-7"),
        ["thinking", "context", "fast"]
    );
    let thinking = &opus.options[0];
    assert_eq!(thinking.default_choice, "true");
    // GPT's `none` and `extra-high`.
    assert_eq!(
        model("gpt-5.5").reasoning_levels,
        [Minimal, Low, Medium, High, XHigh]
    );
    assert_eq!(option_ids("gpt-5.5"), ["context", "fast"]);
    assert_eq!(
        model("gemini-4-neon").reasoning_levels,
        [Low, Medium, High, XHigh]
    );
    assert_eq!(option_ids("gemini-4-neon"), ["context"]);
    // Fast as the picker's toggle reads it: `fast` with a `true` choice.
    let composer = model("composer-2.5");
    assert!(composer.reasoning_levels.is_empty());
    let fast = &composer.options[0];
    assert_eq!(fast.id, "fast");
    assert!(fast.choices.iter().any(|c| c.id == "true"));
    assert_eq!(fast.default_choice, "true");
}

#[tokio::test]
async fn cursor_discovery_without_the_list_reads_the_session() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("old"), "").unwrap();
    let models = harness(dir.path())
        .model_catalog(true)
        .await
        .unwrap()
        .models;
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "claude-opus-4-7",
            "gpt-5.5",
            "gemini-4-neon",
            "composer-2.5"
        ]
    );
    // Only the current model's parameters are on the session.
    assert_eq!(models[0].reasoning_levels.len(), 5);
    let options: Vec<&str> = models[0].options.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(options, ["thinking", "context", "fast"]);
    assert!(models[1].reasoning_levels.is_empty() && models[1].options.is_empty());
}

#[tokio::test]
async fn cursor_run_selects_the_model_then_its_effort_and_options() {
    let dir = tempfile::tempdir().unwrap();
    let mut req = request("gpt-5.5");
    req.reasoning = Some(ReasoningLevel::High);
    req.model_options.insert("fast".into(), json!("false"));
    req.model_options.insert("context".into(), json!("272k"));
    run(&harness(dir.path()), req, Vec::new()).await;
    // The switch restores gpt-5.5's saved parameters; each chosen one is
    // set after it, under gpt-5.5's own effort id.
    assert_eq!(
        config_sets(dir.path()),
        [
            "model=gpt-5.5",
            "context=272k",
            "reasoning=high",
            "fast=false"
        ]
    );
    assert_eq!(
        prompted(dir.path()),
        [json!({"model": "gpt-5.5", "context": "272k", "reasoning": "high", "fast": "false"})]
    );
}

#[tokio::test]
async fn cursor_saved_variant_id_runs_its_base_model_with_its_parameters() {
    let dir = tempfile::tempdir().unwrap();
    let mut req = request("gemini-4-neon[context=300k,reasoning_effort=medium]");
    req.model_options.insert("context".into(), json!("1m"));
    run(&harness(dir.path()), req, Vec::new()).await;
    // The run's own choice wins over the id's.
    assert_eq!(
        prompted(dir.path()),
        [json!({"model": "gemini-4-neon", "context": "1m", "reasoning_effort": "medium"})]
    );

    let dir = tempfile::tempdir().unwrap();
    let mut req = request("claude-opus-4-7[thinking=false,context=300k,effort=high,fast=false]");
    req.reasoning = Some(ReasoningLevel::Low);
    run(&harness(dir.path()), req, Vec::new()).await;
    assert_eq!(
        prompted(dir.path()),
        [
            json!({"model": "claude-opus-4-7", "thinking": "false", "context": "300k", "effort": "low", "fast": "false"})
        ]
    );
}

#[tokio::test]
async fn cursor_model_switch_on_the_live_session_selects_the_model_first() {
    let dir = tempfile::tempdir().unwrap();
    let opening = request("composer-2.5");
    let mut next = request("gemini-4-neon");
    next.reasoning = Some(ReasoningLevel::Max);
    next.model_options.insert("context".into(), json!("300k"));
    let harness = harness(dir.path());
    assert!(harness.reconfigures_in_place(&opening, &next));
    run(&harness, opening, vec![next]).await;
    assert_eq!(
        config_sets(dir.path()),
        [
            "model=composer-2.5",
            "model=gemini-4-neon",
            "context=300k",
            "reasoning_effort=xhigh"
        ]
    );
    assert_eq!(
        prompted(dir.path()),
        [
            json!({"model": "composer-2.5", "fast": "false"}),
            json!({"model": "gemini-4-neon", "context": "300k", "reasoning_effort": "xhigh"}),
        ]
    );
}

#[tokio::test]
async fn cursor_run_injects_api_key_from_sdk_auth_json() {
    let dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    write_sdk_auth(
        home.path(),
        r#"{"version":1,"apiKey":"sdk-key-from-auth-json","apiKeyExpiresAtMs":99999999999999}"#,
    );
    let mut req = request("composer-2.5");
    req.env.insert(
        "HOME".into(),
        home.path().to_string_lossy().into_owned(),
    );
    run(&harness(dir.path()), req, Vec::new()).await;
    assert_eq!(
        seen_api_keys(dir.path()),
        [Some("sdk-key-from-auth-json".to_owned())]
    );
}

#[tokio::test]
async fn cursor_run_preserves_explicit_api_key_over_sdk_auth_json() {
    let dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    write_sdk_auth(
        home.path(),
        r#"{"version":1,"apiKey":"sdk-key-from-auth-json","apiKeyExpiresAtMs":99999999999999}"#,
    );
    let mut req = request("composer-2.5");
    req.env.insert(
        "HOME".into(),
        home.path().to_string_lossy().into_owned(),
    );
    req.env
        .insert("CURSOR_API_KEY".into(), "explicit-run-key".into());
    run(&harness(dir.path()), req, Vec::new()).await;
    assert_eq!(
        seen_api_keys(dir.path()),
        [Some("explicit-run-key".to_owned())]
    );
}

#[tokio::test]
async fn cursor_run_falls_back_cleanly_when_sdk_auth_is_missing_malformed_or_expired() {
    // Missing auth.json
    let dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut req = request("composer-2.5");
    req.env.insert(
        "HOME".into(),
        home.path().to_string_lossy().into_owned(),
    );
    run(&harness(dir.path()), req.clone(), Vec::new()).await;
    assert_eq!(seen_api_keys(dir.path()), [None]);

    // Malformed auth.json
    let dir = tempfile::tempdir().unwrap();
    write_sdk_auth(home.path(), "{not valid json");
    run(&harness(dir.path()), req.clone(), Vec::new()).await;
    assert_eq!(seen_api_keys(dir.path()), [None]);

    // Expired auth.json
    let dir = tempfile::tempdir().unwrap();
    write_sdk_auth(
        home.path(),
        r#"{"version":1,"apiKey":"expired-key","apiKeyExpiresAtMs":1000}"#,
    );
    run(&harness(dir.path()), req, Vec::new()).await;
    assert_eq!(seen_api_keys(dir.path()), [None]);
}

#[tokio::test]
async fn cursor_prewarm_retires_stale_process_when_sdk_auth_changes() {
    let dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    write_sdk_auth(
        home.path(),
        r#"{"version":1,"apiKey":"account-a-key","apiKeyExpiresAtMs":99999999999999}"#,
    );
    let harness = harness(dir.path());
    let mut req = request("composer-2.5");
    req.env.insert(
        "HOME".into(),
        home.path().to_string_lossy().into_owned(),
    );
    harness.prewarm("chat-1", req.clone()).await.unwrap();

    // Switch account in ~/.cursor/sdk/auth.json before the first message lands.
    write_sdk_auth(
        home.path(),
        r#"{"version":1,"apiKey":"account-b-key","apiKeyExpiresAtMs":99999999999999}"#,
    );

    let (controls, _steer, _token) = controls();
    let mut stream = harness
        .run_warm("chat-1", req, controls)
        .await
        .expect("run_warm starts");
    loop {
        let event = tokio::time::timeout(Duration::from_secs(10), stream.next())
            .await
            .expect("event in time")
            .expect("stream open")
            .expect("stream event");
        if let AgentEvent::Done { status, error, .. } = event {
            assert_eq!(status, DoneStatus::Completed, "{error:?}");
            break;
        }
    }
    let keys = seen_api_keys(dir.path());
    assert_eq!(
        keys.last().cloned().flatten().as_deref(),
        Some("account-b-key"),
        "expected fresh process with account-b-key, saw {keys:?}"
    );
}
