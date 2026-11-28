//! Sleep, end to end: the RPC an agent's `sleep` tool reaches, the record that
//! outlives the turn, and the prompt that arrives when it comes due.
//!
//! The unit tests cover the store and the timer in isolation. What only this
//! level can show is the part the feature is actually for — that a chat whose
//! turn has fully ended starts a *new* turn by itself at the wake time, with
//! the reason it slept in the prompt.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;

use serde_json::json;
use zeron_doc::{
    COMMAND_DEFAULT_TTL_MS, MessagePart, MessageRole, MessageStatus, SessionCommandEntry,
    SessionCommandPayload, SessionCommandStatus, SessionMessageEntry,
};
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_harness::{Harness, HarnessError, RunControls};
use zeron_proto::sleep::WAKE_OPENER;
use zeron_proto::{
    AgentEvent, DoneStatus, HarnessId, Model, ReasoningLevel, RunRequest, SandboxLevel,
    SteeringMode,
};
use zeron_rpc::{LinkCache, LinkCacheConfig, StaticToken, methods};

const CHAT: &str = "chat-sleep";

/// Echoes each prompt back, so the transcript records what the agent was woken
/// with as well as that it woke.
struct EchoHarness;

#[async_trait]
impl Harness for EchoHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Mock
    }
    fn display_name(&self) -> &str {
        "Echo"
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
        let mut events: Vec<Result<AgentEvent, HarnessError>> = vec![Ok(
            AgentEvent::SessionStarted {
                harness: HarnessId::Mock,
                model: "mock-1".into(),
                tools: vec![],
                cwd: request.cwd.clone(),
                session_id: "sess-sleep".into(),
                assistant_message_id: format!("a-{}", request.prompt.len()),
            },
        )];
        match request.prompt.as_str() {
            "CLOSING_SEND_TO_PARENT" => {
                events.push(Ok(AgentEvent::ToolCall {
                    id: "tc-send".into(),
                    call: zeron_proto::ToolCall::Mcp {
                        server: "zeron".into(),
                        tool: "send_message".into(),
                        input: Some(json!({ "chat": CHAT, "text": "done" })),
                    },
                }));
                events.push(Ok(AgentEvent::ToolResult {
                    id: "tc-send".into(),
                    output: Some(json!({ "chatId": CHAT }).to_string()),
                    exit_code: None,
                    is_error: false,
                    diff: None,
                    image_payloads: Vec::new(),
                    preview_paths: Vec::new(),
                }));
                events.push(Ok(AgentEvent::TextDelta {
                    text: "Reported.".into(),
                }));
            }
            "INTERIM_SEND_THEN_EXEC" => {
                events.push(Ok(AgentEvent::ToolCall {
                    id: "tc-interim".into(),
                    call: zeron_proto::ToolCall::Mcp {
                        server: "zeron".into(),
                        tool: "send_message".into(),
                        input: Some(json!({ "chat": CHAT, "text": "halfway" })),
                    },
                }));
                events.push(Ok(AgentEvent::ToolResult {
                    id: "tc-interim".into(),
                    output: Some(json!({ "chatId": CHAT }).to_string()),
                    exit_code: None,
                    is_error: false,
                    diff: None,
                    image_payloads: Vec::new(),
                    preview_paths: Vec::new(),
                }));
                events.push(Ok(AgentEvent::ToolCall {
                    id: "tc-exec".into(),
                    call: zeron_proto::ToolCall::Exec {
                        command: "cargo test".into(),
                    },
                }));
                events.push(Ok(AgentEvent::ToolResult {
                    id: "tc-exec".into(),
                    output: Some("ok".into()),
                    exit_code: Some(0),
                    is_error: false,
                    diff: None,
                    image_payloads: Vec::new(),
                    preview_paths: Vec::new(),
                }));
                events.push(Ok(AgentEvent::TextDelta {
                    text: "All green.".into(),
                }));
            }
            "CLOSING_SEND_TO_OTHER" => {
                events.push(Ok(AgentEvent::ToolCall {
                    id: "tc-other".into(),
                    call: zeron_proto::ToolCall::Mcp {
                        server: "zeron".into(),
                        tool: "send_message".into(),
                        input: Some(json!({ "chat": "chat-other", "text": "fyi" })),
                    },
                }));
                events.push(Ok(AgentEvent::ToolResult {
                    id: "tc-other".into(),
                    output: Some(json!({ "chatId": "chat-other" }).to_string()),
                    exit_code: None,
                    is_error: false,
                    diff: None,
                    image_payloads: Vec::new(),
                    preview_paths: Vec::new(),
                }));
                events.push(Ok(AgentEvent::TextDelta {
                    text: "Done.".into(),
                }));
            }
            _ => {
                events.push(Ok(AgentEvent::TextDelta {
                    text: format!("echo: {}", request.prompt),
                }));
            }
        }
        events.push(Ok(AgentEvent::Done {
            status: DoneStatus::Completed,
            result: None,
            error: None,
            session_id: Some("sess-sleep".into()),
        }));
        Ok(futures::stream::iter(events).boxed())
    }
}

async fn wait_for<F>(mut predicate: F, what: &str)
where
    F: FnMut() -> bool,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while !predicate() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn entries(core: &EngineCore) -> Vec<SessionMessageEntry> {
    core.doc_host
        .open(CHAT)
        .ok()
        .and_then(|h| h.doc().read_entries().ok())
        .unwrap_or_default()
}

fn assistant_replies(core: &EngineCore) -> usize {
    entries(core)
        .iter()
        .filter(|e| e.role == MessageRole::Assistant && e.status == Some(MessageStatus::Complete))
        .count()
}

fn user_text(core: &EngineCore) -> Vec<String> {
    entries(core)
        .iter()
        .filter(|e| e.role == MessageRole::User)
        .map(|e| {
            e.parts
                .iter()
                .filter_map(|part| match part {
                    MessagePart::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("")
        })
        .collect()
}

fn run(prompt: &str, message_id: &str) -> SessionCommandPayload {
    SessionCommandPayload::Run {
        request: RunRequest {
            env: Default::default(),
            prompt: prompt.into(),
            harness: None,
            model: None,
            reasoning: None,
            model_options: Default::default(),
            cwd: "~".into(),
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
    }
}

fn first_turn() -> SessionCommandPayload {
    run("watch the deploy", "msg-sleep-1")
}

fn wall_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_millis() as i64
}

async fn schedule_long_sleep(core: &EngineCore) {
    let client = zeron_rpc::memory_client(core.rpc_service());
    client
        .call(
            methods::SLEEP,
            json!({
                "chatId": CHAT,
                "durationMs": 3_600_000,
                "reason": "the deploy to finish",
                "wakePrompt": "check the smoke tests",
            }),
        )
        .await
        .expect("Sleep");
    // The UI follows WatchSleeps; its first frame must already carry the
    // sleep, or the chat reads as idle while it waits.
    let mut watch = client
        .subscribe(methods::WATCH_SLEEPS, json!({}))
        .await
        .expect("WatchSleeps");
    let frame = watch.recv().await.expect("current sleeps frame");
    assert_eq!(frame["sleeps"][0]["chatId"], CHAT, "{frame}");
    assert_eq!(frame["sleeps"][0]["reason"], "the deploy to finish");
}

async fn assert_sleep_cleared_without_wake(core: &EngineCore) {
    let client = zeron_rpc::memory_client(core.rpc_service());
    let listed = client
        .call(methods::LIST_SLEEPS, json!({}))
        .await
        .expect("ListSleeps");
    assert!(
        listed["sleeps"].as_array().expect("sleeps").is_empty(),
        "the user's message must remove the timer: {listed}"
    );
    assert!(
        user_text(core)
            .iter()
            .all(|text| !text.starts_with(WAKE_OPENER)),
        "silent cancellation must not inject a wake prompt"
    );
}

async fn engine(dir: &std::path::Path) -> EngineCore {
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(EchoHarness));
    let core = EngineCore::assemble(dir, Arc::new(registry), HarnessId::Mock, None)
        .expect("engine core assembles");
    let client = zeron_rpc::memory_client(core.rpc_service());
    client
        .call(
            methods::MUTATE,
            json!({ "op": "createChat", "chatId": CHAT, "deviceId": core.device_id }),
        )
        .await
        .expect("createChat");
    // Pre-title so the auto-titler's own harness request stays out of the way.
    core.workspace
        .rename_chat(CHAT, "Pre-titled")
        .expect("rename chat");
    core.doc_host
        .queue_command(CHAT, first_turn())
        .expect("queue first turn");
    wait_for(|| assistant_replies(&core) == 1, "the first turn to end").await;
    core
}

/// The whole feature in one pass: an idle chat, a sleep, then a turn nobody
/// asked for arriving on time with the reason attached.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sleeping_chat_wakes_itself_with_the_reason_it_slept() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = engine(&tmp.path().join("data")).await;
    let client = zeron_rpc::memory_client(core.rpc_service());

    let result = client
        .call(
            methods::SLEEP,
            json!({
                "chatId": CHAT,
                "durationMs": 1_200,
                "reason": "the deploy to finish",
                "wakePrompt": "check the smoke tests",
            }),
        )
        .await
        .expect("Sleep");
    assert_eq!(result["scheduled"]["chatId"], CHAT);
    assert_eq!(result["scheduled"]["reason"], "the deploy to finish");
    assert!(
        result.get("replaced").is_none(),
        "nothing to replace: {result}"
    );

    // Visible while it waits — this is what tells a user why a chat is quiet.
    let listed = client
        .call(methods::LIST_SLEEPS, json!({}))
        .await
        .expect("ListSleeps");
    assert_eq!(listed["sleeps"].as_array().expect("sleeps").len(), 1);

    // The turn is over and no process is held; the wake has to come from the
    // engine's own timer.
    wait_for(|| assistant_replies(&core) == 2, "the wake to start a turn").await;

    let prompts = user_text(&core);
    let woken = prompts.last().expect("a second user message");
    assert!(woken.contains("Waking up"), "{woken}");
    assert!(woken.contains("the deploy to finish"), "{woken}");
    assert!(woken.contains("check the smoke tests"), "{woken}");

    // Fired means gone: nothing should wake this chat a second time.
    let after = client
        .call(methods::LIST_SLEEPS, json!({}))
        .await
        .expect("ListSleeps");
    assert!(
        after["sleeps"].as_array().expect("sleeps").is_empty(),
        "a fired sleep must not linger: {after}"
    );

    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_user_run_silently_cancels_a_pending_sleep() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = engine(&tmp.path().join("data")).await;
    schedule_long_sleep(&core).await;

    core.doc_host
        .queue_command(CHAT, run("the deploy is ready", "msg-after-sleep"))
        .expect("queue user run");
    wait_for(
        || assistant_replies(&core) == 2,
        "the user's message to start a turn",
    )
    .await;

    assert_sleep_cleared_without_wake(&core).await;
    assert_eq!(
        user_text(&core).last().map(String::as_str),
        Some("the deploy is ready")
    );
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_synced_doc_run_silently_cancels_a_pending_sleep() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = engine(&tmp.path().join("data")).await;
    schedule_long_sleep(&core).await;

    // iOS writes this ledger entry straight into the synced SessionDoc rather
    // than calling DocHost::queue_command. The host-side executor is therefore
    // the global cancellation boundary.
    let now = wall_now_ms();
    let handle = core.doc_host.open(CHAT).expect("open chat");
    handle
        .doc()
        .queue_command(&SessionCommandEntry {
            id: "synced-run-after-sleep".into(),
            payload: run("sent from a synced client", "msg-synced-after-sleep"),
            issued_by: "ios-test".into(),
            issued_at: now,
            based_on: None,
            expires_at: Some(now + COMMAND_DEFAULT_TTL_MS),
            status: SessionCommandStatus::Pending,
            resolution: None,
        })
        .expect("write synced command");
    wait_for(
        || assistant_replies(&core) == 2,
        "the synced command to start a turn",
    )
    .await;

    assert_sleep_cleared_without_wake(&core).await;
    assert_eq!(
        user_text(&core).last().map(String::as_str),
        Some("sent from a synced client")
    );
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_user_message_silently_cancels_a_pending_sleep() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = engine(&tmp.path().join("data")).await;
    schedule_long_sleep(&core).await;

    core.doc_host
        .queue_message(CHAT, "the result arrived", Vec::new())
        .expect("queue user message");
    wait_for(
        || assistant_replies(&core) == 2,
        "the queued message to start a turn",
    )
    .await;

    assert_sleep_cleared_without_wake(&core).await;
    assert_eq!(
        user_text(&core).last().map(String::as_str),
        Some("the result arrived")
    );
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_sleep_replaces_the_first_and_cancel_undoes_it() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = engine(&tmp.path().join("data")).await;
    let client = zeron_rpc::memory_client(core.rpc_service());

    for _ in 0..2 {
        client
            .call(
                methods::SLEEP,
                json!({ "chatId": CHAT, "durationMs": 3_600_000 }),
            )
            .await
            .expect("Sleep");
    }
    let listed = client
        .call(methods::LIST_SLEEPS, json!({}))
        .await
        .expect("ListSleeps");
    assert_eq!(
        listed["sleeps"].as_array().expect("sleeps").len(),
        1,
        "one chat holds one timer: {listed}"
    );

    let cancelled = client
        .call(methods::SLEEP, json!({ "chatId": CHAT, "cancel": true }))
        .await
        .expect("cancel");
    assert_eq!(cancelled["cancelled"], true);
    assert_eq!(cancelled["replaced"]["chatId"], CHAT);

    let after = client
        .call(methods::LIST_SLEEPS, json!({}))
        .await
        .expect("ListSleeps");
    assert!(after["sleeps"].as_array().expect("sleeps").is_empty());

    // A wait too short to be worth a turn, and one long enough to be a typo.
    for bad in [json!(10), json!(30 * 86_400_000i64)] {
        let err = client
            .call(methods::SLEEP, json!({ "chatId": CHAT, "durationMs": bad }))
            .await;
        assert!(err.is_err(), "{bad} must be refused");
    }

    core.shutdown().await;
}

/// Sleeps are kept where the docs are, so the promise survives the process.
/// The app or phone showing a chat another device hosts: its own engine
/// holds no sleep for it, so it reads the list and wakes the chat on the
/// host, through the host's relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_viewport_on_another_device_sees_and_wakes_the_hosts_sleep() {
    let (relay_url, relay) = crate::support::voice_relay::fake_device_room().await;
    let host_dir = tempfile::tempdir().expect("tempdir");
    let host = engine(&host_dir.path().join("data")).await;
    let _host_relay = host.start_host_relay(&relay_url);
    let host_id = host.device_id.clone();
    schedule_long_sleep(&host).await;

    let viewer_dir = tempfile::tempdir().expect("tempdir");
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(EchoHarness));
    let viewer = EngineCore::assemble(
        &viewer_dir.path().join("data"),
        Arc::new(registry),
        HarnessId::Mock,
        None,
    )
    .expect("viewer engine assembles");
    let mut links = LinkCacheConfig::new(relay_url, Arc::new(StaticToken("test-user".into())));
    links.probe_timeout = Duration::from_secs(5);
    viewer.set_links(LinkCache::new(links));
    let client = zeron_rpc::memory_client(viewer.rpc_service());

    // The host relay dials with backoff; wait for its session.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while let Err(err) = client
        .call(
            methods::LIST_HARNESSES,
            json!({ "targetDeviceId": host_id }),
        )
        .await
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "relay never came up: {err}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // The sleep is the host's alone.
    let mut own = client
        .subscribe(methods::WATCH_SLEEPS, json!({}))
        .await
        .expect("the viewer's own WatchSleeps");
    assert_eq!(own.recv().await, Some(json!({ "sleeps": [] })));
    let mut hosted = client
        .subscribe(methods::WATCH_SLEEPS, json!({ "targetDeviceId": host_id }))
        .await
        .expect("the host's WatchSleeps");
    let frame = hosted.recv().await.expect("the host's sleeps");
    assert_eq!(frame["sleeps"][0]["chatId"], CHAT, "{frame}");
    assert_eq!(frame["sleeps"][0]["reason"], "the deploy to finish");

    // Asked of the viewer's engine, there is nothing to wake.
    let unaddressed = client
        .call(methods::WAKE_NOW, json!({ "chatId": CHAT }))
        .await
        .expect("unaddressed WakeNow");
    assert!(unaddressed.get("replaced").is_none(), "{unaddressed}");
    assert_eq!(assistant_replies(&host), 1);

    let woken = client
        .call(
            methods::WAKE_NOW,
            json!({ "chatId": CHAT, "targetDeviceId": host_id }),
        )
        .await
        .expect("WakeNow on the host");
    assert_eq!(woken["replaced"]["chatId"], CHAT, "{woken}");
    wait_for(
        || assistant_replies(&host) == 2,
        "the wake to start a turn on the host",
    )
    .await;
    let prompts = user_text(&host);
    let prompt = prompts.last().expect("a wake prompt");
    assert!(prompt.contains("Waking up"), "{prompt}");
    assert!(prompt.contains("the deploy to finish"), "{prompt}");

    // The followed list empties, which is what takes the trailer down.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let frame = tokio::time::timeout_at(deadline, hosted.recv())
            .await
            .expect("the host's list to empty")
            .expect("the host's WatchSleeps stays open");
        if frame["sleeps"].as_array().is_some_and(Vec::is_empty) {
            break;
        }
    }
    assert!(
        own.try_recv().is_err(),
        "the viewer's engine listed a sleep"
    );

    drop((own, hosted));
    viewer.shutdown().await;
    host.shutdown().await;
    relay.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pending_sleep_survives_an_engine_restart() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let data = tmp.path().join("data");
    {
        let core = engine(&data).await;
        let client = zeron_rpc::memory_client(core.rpc_service());
        client
            .call(
                methods::SLEEP,
                json!({ "chatId": CHAT, "durationMs": 3_600_000, "reason": "overnight" }),
            )
            .await
            .expect("Sleep");
        core.shutdown().await;
    }

    let registry = HarnessRegistry::new();
    registry.register(Arc::new(EchoHarness));
    let core = EngineCore::assemble(&data, Arc::new(registry), HarnessId::Mock, None)
        .expect("engine reassembles");
    let client = zeron_rpc::memory_client(core.rpc_service());
    let listed = client
        .call(methods::LIST_SLEEPS, json!({}))
        .await
        .expect("ListSleeps");
    let sleeps = listed["sleeps"].as_array().expect("sleeps");
    assert_eq!(
        sleeps.len(),
        1,
        "the sleep must outlive the engine: {listed}"
    );
    assert_eq!(sleeps[0]["chatId"], CHAT);
    assert_eq!(sleeps[0]["reason"], "overnight");

    core.shutdown().await;
}

const WORKER: &str = "chat-worker";

fn texts_in(core: &EngineCore, chat: &str, role: MessageRole) -> Vec<String> {
    core.doc_host
        .open(chat)
        .ok()
        .and_then(|h| h.doc().read_entries().ok())
        .unwrap_or_default()
        .iter()
        .filter(|e| e.role == role && e.status != Some(MessageStatus::Streaming))
        .map(|e| {
            e.parts
                .iter()
                .filter_map(|part| match part {
                    MessagePart::Text { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("")
        })
        .collect()
}

/// A second chat, created and titled but never run: the one being waited on.
async fn add_worker(core: &EngineCore) {
    let client = zeron_rpc::memory_client(core.rpc_service());
    client
        .call(
            methods::MUTATE,
            json!({ "op": "createChat", "chatId": WORKER, "deviceId": core.device_id }),
        )
        .await
        .expect("createChat worker");
    core.workspace
        .rename_chat(WORKER, "Worker")
        .expect("rename worker");
}

/// The coordinator's case: it parks on a worker, the worker runs, and the
/// coordinator gets a new turn carrying the worker's actual last message —
/// with no tool call held open in between.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_sleeping_on_another_wakes_with_its_reply() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = engine(&tmp.path().join("data")).await;
    add_worker(&core).await;
    let client = zeron_rpc::memory_client(core.rpc_service());

    let result = client
        .call(
            methods::SLEEP,
            json!({
                "chatId": CHAT,
                "untilChats": [{ "chatId": WORKER, "title": "Worker" }],
                "reason": "the worker to finish",
            }),
        )
        .await
        .expect("Sleep untilChats");
    assert_eq!(result["scheduled"]["untilChats"][0]["chatId"], WORKER);

    core.doc_host
        .queue_command(WORKER, run("build the parser", "msg-worker-1"))
        .expect("queue worker turn");
    wait_for(
        || assistant_replies(&core) == 2,
        "the worker finishing to wake the sleeping chat",
    )
    .await;

    let woken = user_text(&core).last().cloned().expect("a wake prompt");
    assert!(woken.starts_with(WAKE_OPENER), "{woken}");
    assert!(
        woken.contains("Worker (chat-wor) ended its turn"),
        "{woken}"
    );
    assert!(woken.contains("echo: build the parser"), "{woken}");
    let listed = client
        .call(methods::LIST_SLEEPS, json!({}))
        .await
        .expect("ListSleeps");
    assert!(listed["sleeps"].as_array().expect("sleeps").is_empty());
    core.shutdown().await;
}

/// A pushed reply: the sender carries on (here, the user even talks to it),
/// and the recipient's last message still arrives as its own prompt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pushed_reply_arrives_in_the_sender() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = engine(&tmp.path().join("data")).await;
    add_worker(&core).await;
    let client = zeron_rpc::memory_client(core.rpc_service());

    let watch = client
        .call(
            methods::EXPECT_REPLY,
            json!({ "chatId": CHAT, "from": { "chatId": WORKER, "title": "Worker" } }),
        )
        .await
        .expect("ExpectReply");
    assert_eq!(watch["from"]["chatId"], WORKER);

    // The user's message does not cancel a pushed reply.
    core.doc_host
        .queue_command(CHAT, run("anything new?", "msg-user-2"))
        .expect("queue user turn");
    wait_for(|| assistant_replies(&core) == 2, "the user's turn").await;

    core.doc_host
        .queue_command(WORKER, run("write the tests", "msg-worker-2"))
        .expect("queue worker turn");
    wait_for(
        || assistant_replies(&core) == 3,
        "the worker's reply to reach the sender",
    )
    .await;

    let delivered = user_text(&core).last().cloned().expect("a reply prompt");
    let routed = zeron_proto::chat_wait::parse_routed(&delivered).expect("a routed reply");
    assert_eq!(routed.kind, zeron_proto::chat_wait::RoutedKind::Reply);
    assert_eq!(routed.title, "Worker");
    assert_eq!(routed.chat_id, WORKER);
    assert_eq!(routed.body, "echo: write the tests");
    assert_eq!(
        texts_in(&core, WORKER, MessageRole::Assistant),
        vec!["echo: write the tests".to_owned()]
    );
    core.shutdown().await;
}

/// Engine-side dedup safety net: a child whose closing action is `send_message`
/// to the watching parent suppresses the redundant `[Reply from ...]` wake,
/// while an interim `send_message` followed by more tool work — or a closing
/// `send_message` to another chat — still delivers `[Reply from ...]`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pushed_reply_dedup_suppresses_closing_send_to_parent_only() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = engine(&tmp.path().join("data")).await;
    add_worker(&core).await;
    let client = zeron_rpc::memory_client(core.rpc_service());

    // 1. Closing send_message to parent suppresses the redundant pushed reply.
    client
        .call(
            methods::EXPECT_REPLY,
            json!({ "chatId": CHAT, "from": { "chatId": WORKER, "title": "Worker" } }),
        )
        .await
        .expect("ExpectReply 1");
    core.doc_host
        .queue_command(WORKER, run("CLOSING_SEND_TO_PARENT", "msg-w-1"))
        .expect("queue worker turn 1");
    wait_for(
        || texts_in(&core, WORKER, MessageRole::Assistant).len() == 1,
        "worker turn 1 to finish",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        assistant_replies(&core),
        1,
        "parent must not receive a redundant [Reply from ...] wake"
    );

    // 2. Interim send_message to parent followed by another tool call still delivers.
    client
        .call(
            methods::EXPECT_REPLY,
            json!({ "chatId": CHAT, "from": { "chatId": WORKER, "title": "Worker" } }),
        )
        .await
        .expect("ExpectReply 2");
    core.doc_host
        .queue_command(WORKER, run("INTERIM_SEND_THEN_EXEC", "msg-w-2"))
        .expect("queue worker turn 2");
    wait_for(
        || assistant_replies(&core) == 2,
        "interim send + work to still deliver final reply",
    )
    .await;
    let delivered = user_text(&core).last().cloned().expect("reply 2");
    let routed = zeron_proto::chat_wait::parse_routed(&delivered).expect("routed reply 2");
    assert_eq!(routed.body, "All green.");

    // 3. Closing send_message to a different chat still delivers to parent.
    client
        .call(
            methods::EXPECT_REPLY,
            json!({ "chatId": CHAT, "from": { "chatId": WORKER, "title": "Worker" } }),
        )
        .await
        .expect("ExpectReply 3");
    core.doc_host
        .queue_command(WORKER, run("CLOSING_SEND_TO_OTHER", "msg-w-3"))
        .expect("queue worker turn 3");
    wait_for(
        || assistant_replies(&core) == 3,
        "send to other chat to still deliver reply to parent",
    )
    .await;
    let delivered = user_text(&core).last().cloned().expect("reply 3");
    let routed = zeron_proto::chat_wait::parse_routed(&delivered).expect("routed reply 3");
    assert_eq!(routed.body, "Done.");

    core.shutdown().await;
}
