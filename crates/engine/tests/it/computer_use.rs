//! Computer use over RPC: what the surface answers, what it refuses, and who
//! can approve it.
//!
//! Nothing here clicks. The tests that would need to move a real pointer are
//! the ones a CI machine cannot honestly run, so they live in the
//! `computer_*` examples instead; these cover the wiring and the guardrails
//! that must hold whether or not a desktop (or the Screen Recording and
//! Accessibility grants) is attached.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use zeron_doc::SessionCommandPayload;
use zeron_engine::computer_use::{approve_from_desktop, deny_from_desktop, revoke_from_desktop};
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_harness::{Harness, HarnessError, RunControls};
use zeron_proto::computer_use::{
    ComputerPermissions, ComputerShot, ComputerUnlockStatus, ComputerUseState,
};
use zeron_proto::{
    AgentEvent, DoneStatus, HarnessId, Model, ReasoningLevel, RunRequest, SandboxLevel,
    SteeringMode,
};
use zeron_rpc::{RpcClient, methods};

/// Opens a turn and holds it until released: approval can only be asked for
/// while the agent's tool call (and so its turn) is live.
struct HeldTurnHarness {
    release: Arc<AtomicBool>,
}

#[async_trait]
impl Harness for HeldTurnHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Mock
    }
    fn display_name(&self) -> &str {
        "Held"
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
        let release = self.release.clone();
        let opening = futures::stream::iter(vec![Ok(AgentEvent::SessionStarted {
            harness: HarnessId::Mock,
            model: "mock-1".into(),
            tools: vec![],
            cwd: request.cwd.clone(),
            session_id: "sess-computer".into(),
            assistant_message_id: format!("a-{}", request.prompt.len()),
        })]);
        let tail = futures::stream::once(async move {
            while !release.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok(AgentEvent::Done {
                status: DoneStatus::Completed,
                result: None,
                error: None,
                session_id: Some("sess-computer".into()),
            })
        });
        Ok(opening.chain(tail).boxed())
    }
}

struct Fixture {
    core: EngineCore,
    release: Arc<AtomicBool>,
    workspace: tempfile::TempDir,
    _data: tempfile::TempDir,
}

async fn fixture(chat: &str) -> Fixture {
    let data = tempfile::tempdir().expect("tempdir");
    let workspace = tempfile::tempdir().expect("workspace");
    let release = Arc::new(AtomicBool::new(false));
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(HeldTurnHarness {
        release: release.clone(),
    }));
    let core = EngineCore::assemble(
        &data.path().join("data"),
        Arc::new(registry),
        HarnessId::Mock,
        None,
    )
    .expect("engine core assembles");
    let client = zeron_rpc::memory_client(core.rpc_service());
    let cwd = workspace.path().to_string_lossy().into_owned();
    client
        .call(
            methods::MUTATE,
            json!({ "op": "createChat", "chatId": chat, "deviceId": core.device_id, "cwd": cwd }),
        )
        .await
        .expect("createChat");
    core.workspace
        .rename_chat(chat, "Pre-titled")
        .expect("rename chat");
    Fixture {
        core,
        release,
        workspace,
        _data: data,
    }
}

async fn wait_for<F: FnMut() -> bool>(mut predicate: F, what: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while !predicate() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

fn message_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!("msg-computer-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

async fn start_turn(f: &Fixture, chat: &str) {
    f.release.store(false, Ordering::SeqCst);
    f.core
        .doc_host
        .queue_command(
            chat,
            SessionCommandPayload::Run {
                request: RunRequest {
                    prompt: "reproduce the drag bug".into(),
                    harness: None,
                    model: None,
                    reasoning: None,
                    model_options: Default::default(),
                    cwd: f.workspace.path().to_string_lossy().into_owned(),
                    sandbox: SandboxLevel::WorkspaceWrite,
                    auto_approve: true,
                    attachments: Vec::new(),
                    worktree: None,
                    resume: None,
                    mcp: None,
                    env: Default::default(),
                    access: Default::default(),
                    extra_mcp: Vec::new(),
                    zeron_mcp_only: false,
                    plan: false,
                    code_mode: false,
                },
                message_id: message_id(),
            },
        )
        .expect("queue run");
    wait_for(
        || f.core.sessions.turn_in_flight(chat),
        "the turn to be in flight",
    )
    .await;
}

async fn end_turn(f: &Fixture, chat: &str) {
    f.release.store(true, Ordering::SeqCst);
    wait_for(|| !f.core.sessions.turn_in_flight(chat), "the turn to end").await;
}

fn unlock_params(chat: &str, holder: &str) -> Value {
    json!({
        "chatId": chat,
        "holderId": holder,
        "reason": "Only the native drag interaction reproduces the bug.",
    })
}

/// Start a blocking `ComputerUnlock` in the background.
fn spawn_unlock(
    f: &Fixture,
    chat: &str,
) -> tokio::task::JoinHandle<Result<Value, zeron_rpc::RpcError>> {
    let client = zeron_rpc::memory_client(f.core.rpc_service());
    let params = unlock_params(chat, "mcp-agent");
    tokio::spawn(async move { client.call(methods::COMPUTER_UNLOCK, params).await })
}

/// The next `WatchComputerUse` frame with an open request for `chat`.
async fn next_request(rx: &mut tokio::sync::mpsc::Receiver<Value>, chat: &str) -> (String, String) {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("a WatchComputerUse frame")
            .expect("stream open");
        let state: ComputerUseState = serde_json::from_value(frame).expect("state frame");
        if let Some(request) = state.pending.into_iter().find(|r| r.chat_id == chat) {
            return (request.request_id, request.reason);
        }
    }
}

async fn unlock_status(
    call: tokio::task::JoinHandle<Result<Value, zeron_rpc::RpcError>>,
) -> ComputerUnlockStatus {
    let value = tokio::time::timeout(Duration::from_secs(10), call)
        .await
        .expect("the unlock returns")
        .expect("unlock task")
        .expect("ComputerUnlock");
    serde_json::from_value(value).expect("unlock status")
}

/// Approve `chat` the only way there is: a live turn asks, and the desktop
/// answers in-process.
async fn approve(f: &Fixture, chat: &str) {
    let client = zeron_rpc::memory_client(f.core.rpc_service());
    let mut rx = client
        .subscribe(methods::WATCH_COMPUTER_USE, json!({}))
        .await
        .expect("WatchComputerUse");
    start_turn(f, chat).await;
    let call = spawn_unlock(f, chat);
    let (request_id, _) = next_request(&mut rx, chat).await;
    assert!(approve_from_desktop(chat, &request_id));
    assert!(unlock_status(call).await.granted);
    end_turn(f, chat).await;
}

async fn gated_calls_refused(client: &RpcClient, chat: &str) {
    for (method, params) in [
        (methods::COMPUTER_SCREENSHOT, json!({ "chatId": chat })),
        (methods::COMPUTER_APPS, json!({ "chatId": chat })),
        (
            methods::COMPUTER_WAIT,
            json!({ "chatId": chat, "timeoutMs": 1 }),
        ),
        (
            methods::COMPUTER_ACT,
            json!({ "chatId": chat, "actions": [{ "action": "screenshot" }] }),
        ),
        // No chat at all is the same as an unapproved one.
        (methods::COMPUTER_SCREENSHOT, json!({})),
    ] {
        let error = client
            .call(method, params)
            .await
            .expect_err("refused without approval")
            .to_string();
        assert!(error.contains("not approved"), "{method}: {error}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_host_desktop_can_approve_and_approval_is_per_chat() {
    const CHAT: &str = "chat-computer";
    const OTHER: &str = "chat-computer-other";
    let f = fixture(CHAT).await;
    let client = zeron_rpc::memory_client(f.core.rpc_service());
    client
        .call(
            methods::MUTATE,
            json!({ "op": "createChat", "chatId": OTHER, "deviceId": f.core.device_id }),
        )
        .await
        .expect("createChat other");
    let mut rx = client
        .subscribe(methods::WATCH_COMPUTER_USE, json!({}))
        .await
        .expect("WatchComputerUse");

    gated_calls_refused(&client, CHAT).await;

    // Asking needs a reason and a live turn to ask on behalf of.
    let no_reason = client
        .call(methods::COMPUTER_UNLOCK, json!({ "chatId": CHAT }))
        .await
        .expect_err("a reason is required");
    assert!(no_reason.to_string().contains("reason"), "{no_reason}");
    let idle = client
        .call(methods::COMPUTER_UNLOCK, unlock_params(CHAT, "mcp-agent"))
        .await
        .expect_err("no live turn");
    assert!(idle.to_string().contains("turn"), "{idle}");

    // The user denies: the agent is told, and nothing opens.
    start_turn(&f, CHAT).await;
    let call = spawn_unlock(&f, CHAT);
    let (request_id, reason) = next_request(&mut rx, CHAT).await;
    assert!(reason.contains("native drag interaction"), "{reason}");
    assert!(
        !approve_from_desktop(OTHER, &request_id),
        "a request only answers for its own chat"
    );
    assert!(deny_from_desktop(CHAT, &request_id));
    let denied = unlock_status(call).await;
    assert!(!denied.granted);
    assert!(
        denied
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("denied")
    );
    gated_calls_refused(&client, CHAT).await;

    // Nothing an agent can reach over RPC grants it: there is no approve
    // method, and the status/watch surface is read-only.
    for method in [
        "ApproveComputerUse",
        "ComputerApprove",
        "SubmitComputerUseApproval",
    ] {
        let error = client
            .call(
                method,
                json!({ "chatId": CHAT, "requestId": request_id, "approved": true }),
            )
            .await
            .expect_err("no such method");
        assert!(
            matches!(error, zeron_rpc::RpcError::UnknownMethod(_)),
            "{method}: {error}"
        );
    }

    // The user approves on the desktop: the waiting unlock returns granted.
    let call = spawn_unlock(&f, CHAT);
    let (request_id, _) = next_request(&mut rx, CHAT).await;
    assert!(approve_from_desktop(CHAT, &request_id));
    assert!(unlock_status(call).await.granted);

    let status = client
        .call(methods::COMPUTER_USE_STATUS, json!({ "chatId": CHAT }))
        .await
        .expect("ComputerUseStatus");
    assert_eq!(status["approved"], true);
    let other = client
        .call(methods::COMPUTER_USE_STATUS, json!({ "chatId": OTHER }))
        .await
        .expect("ComputerUseStatus other");
    assert_eq!(other["approved"], false, "approval is per chat");
    gated_calls_refused(&client, OTHER).await;

    // A second agent (a fresh MCP server) in the approved chat is granted at
    // once, without another prompt, even after the turn ended.
    end_turn(&f, CHAT).await;
    let again: ComputerUnlockStatus = serde_json::from_value(
        tokio::time::timeout(
            Duration::from_secs(1),
            client.call(methods::COMPUTER_UNLOCK, unlock_params(CHAT, "mcp-second")),
        )
        .await
        .expect("an approved chat answers immediately")
        .expect("second unlock"),
    )
    .expect("second status");
    assert!(again.granted);

    // The desktop revokes: the gate closes again.
    assert!(revoke_from_desktop(CHAT));
    gated_calls_refused(&client, CHAT).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_ends_with_its_turn() {
    const CHAT: &str = "chat-computer-turn";
    let f = fixture(CHAT).await;
    let client = zeron_rpc::memory_client(f.core.rpc_service());
    let mut rx = client
        .subscribe(methods::WATCH_COMPUTER_USE, json!({}))
        .await
        .expect("WatchComputerUse");
    start_turn(&f, CHAT).await;
    let call = spawn_unlock(&f, CHAT);
    let (request_id, _) = next_request(&mut rx, CHAT).await;
    f.release.store(true, Ordering::SeqCst);
    let ended = unlock_status(call).await;
    assert!(!ended.granted);
    assert!(
        ended.reason.as_deref().unwrap_or_default().contains("turn"),
        "{ended:?}"
    );
    assert!(
        !approve_from_desktop(CHAT, &request_id),
        "a withdrawn request cannot be approved late"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_survives_an_engine_restart() {
    const CHAT: &str = "chat-computer-restart";
    let f = fixture(CHAT).await;
    approve(&f, CHAT).await;
    let data_dir = f._data.path().join("data");
    f.core.shutdown().await;
    let Fixture {
        core, _data: data, ..
    } = f;
    drop(core);

    let registry = HarnessRegistry::new();
    registry.register(Arc::new(HeldTurnHarness {
        release: Arc::new(AtomicBool::new(true)),
    }));
    let reopened = EngineCore::assemble(&data_dir, Arc::new(registry), HarnessId::Mock, None)
        .expect("engine reassembles");
    let client = zeron_rpc::memory_client(reopened.rpc_service());
    let status = client
        .call(methods::COMPUTER_USE_STATUS, json!({ "chatId": CHAT }))
        .await
        .expect("ComputerUseStatus");
    assert_eq!(status["approved"], true);
    reopened.shutdown().await;
    drop(data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn status_reports_both_grants_and_says_what_is_missing() {
    let f = fixture("chat-computer-status").await;
    let client = zeron_rpc::memory_client(f.core.rpc_service());

    let status = client
        .call(methods::COMPUTER_USE_STATUS, json!({}))
        .await
        .expect("ComputerUseStatus");

    let permissions: ComputerPermissions =
        serde_json::from_value(status["permissions"].clone()).expect("permissions");
    assert_eq!(status["ready"], permissions.is_ready());
    assert_eq!(status["approved"], false);

    // A machine that cannot be driven has to say which grant is missing, or the
    // agent reports a click that silently went nowhere.
    if permissions.is_ready() {
        assert!(status["blocked"].is_null());
    } else {
        let blocked = status["blocked"].as_str().expect("a reason");
        assert!(blocked.contains("System Settings"), "{blocked}");
    }
    assert!(status["displays"].is_array());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_malformed_batch_is_refused_before_anything_moves() {
    let f = fixture("chat-computer-malformed").await;
    let client = zeron_rpc::memory_client(f.core.rpc_service());

    for (arguments, expected) in [
        (json!({}), "actions is required"),
        (json!({ "actions": [] }), "cannot be empty"),
        (json!({ "actions": [{ "action": "teleport" }] }), "teleport"),
        (
            json!({ "actions": [{ "action": "click", "x": 1, "y": 2, "count": 9 }] }),
            "out of range",
        ),
        (
            json!({ "actions": [{ "action": "wait", "ms": 60_000 }] }),
            "limit",
        ),
    ] {
        let error = client
            .call(methods::COMPUTER_ACT, arguments.clone())
            .await
            .expect_err("must be refused")
            .to_string();
        assert!(
            error.contains(expected),
            "{arguments} should mention {expected:?}, said {error}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_valid_batch_names_the_step_that_failed() {
    const CHAT: &str = "chat-computer-launch";
    let f = fixture(CHAT).await;
    approve(&f, CHAT).await;
    let client = zeron_rpc::memory_client(f.core.rpc_service());

    // `launch` with an application that cannot exist: the batch is well-formed,
    // so it gets past validation and fails where it actually runs.
    let result = client
        .call(
            methods::COMPUTER_ACT,
            json!({
                "chatId": CHAT,
                "actions": [{ "action": "launch", "app": "ComputerUseNoSuchApp.app" }],
            }),
        )
        .await;

    match result {
        Ok(outcome) => panic!("a missing app must not report success: {outcome}"),
        Err(error) => {
            let error = error.to_string();
            // Either the machine lacks permission, or the launch failed — both
            // have to be legible enough for an agent to act on.
            assert!(
                error.contains("System Settings") || error.contains("step 0"),
                "{error}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_screenshot_is_addressable_or_it_is_an_error() {
    const CHAT: &str = "chat-computer-shot";
    let f = fixture(CHAT).await;
    approve(&f, CHAT).await;
    let client = zeron_rpc::memory_client(f.core.rpc_service());

    let Ok(value) = client
        .call(methods::COMPUTER_SCREENSHOT, json!({ "chatId": CHAT }))
        .await
    else {
        // Headless or unpermitted: refusing is the correct answer.
        return;
    };

    let shot: ComputerShot = serde_json::from_value(value).expect("decode shot");
    assert!(shot.width > 0 && shot.height > 0);
    assert!(
        std::path::Path::new(&shot.path).exists(),
        "the png must be where it says it is: {}",
        shot.path
    );
    let png = std::fs::read(&shot.path).expect("read png");
    assert_eq!(&png[1..4], b"PNG", "the file must be a real png");
    assert!(
        shot.png_base64.is_some_and(|data| !data.is_empty()),
        "the picture has to travel with the reply, not just its path"
    );

    // Window frames share the screenshot's coordinate space, so anything the
    // apps list reports must be clickable in the picture we just took.
    let apps = client
        .call(methods::COMPUTER_APPS, json!({ "chatId": CHAT }))
        .await
        .expect("ComputerApps");
    for app in apps["apps"].as_array().expect("apps") {
        for window in app["windows"].as_array().expect("windows") {
            let x = window["x"].as_f64().expect("x");
            let y = window["y"].as_f64().expect("y");
            assert!(
                x < f64::from(shot.width) && y < f64::from(shot.height),
                "{app} sits outside the screenshot"
            );
        }
    }
}
