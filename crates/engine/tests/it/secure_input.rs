//! `SecureInput` end to end: an agent asks for a credential, the trusted UI
//! answers over `SubmitSecureInput`, and the host writes it where it was told.
//!
//! The property that matters is negative: the value must never reach
//! anything that persists or syncs. So after a full round trip (plus a decline
//! and a run-ended cancellation), every file under the engine's data dir
//! (docs, journals, registry snapshots), the transcript, the registry row and
//! everything logged at TRACE are searched for the secret.
//!
//! A viewport on another device does the same through the host
//! (`targetDeviceId`), and the engine it forwards through keeps nothing.

use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::{Value, json};
use zeron_doc::{MessageRole, MessageStatus, SessionCommandPayload, SessionMessageEntry};
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_harness::{Harness, HarnessError, RunControls};
use zeron_proto::{
    AgentEvent, DoneStatus, HarnessId, Model, ReasoningLevel, RunRequest, SandboxLevel,
    SteeringMode,
};
use zeron_rpc::{LinkCache, LinkCacheConfig, StaticToken, methods};

const SECRET: &str = "zs-7f3c9e1b-4d2a-secret!";

/// Everything this test's own process logs, at TRACE.
fn captured_logs() -> &'static Arc<Mutex<Vec<u8>>> {
    static LOGS: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOGS.get_or_init(|| {
        let logs = Arc::new(Mutex::new(Vec::new()));
        let sink = logs.clone();
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || Capture(sink.clone()))
            .try_init();
        logs
    })
}

struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Opens a turn and holds it until released: secure input only exists while
/// the agent's tool call (and so its turn) is live.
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
        let opening: Vec<Result<AgentEvent, HarnessError>> = vec![
            Ok(AgentEvent::SessionStarted {
                harness: HarnessId::Mock,
                model: "mock-1".into(),
                tools: vec![],
                cwd: request.cwd.clone(),
                session_id: "sess-secure".into(),
                assistant_message_id: format!("a-{}", request.prompt.len()),
            }),
            Ok(AgentEvent::TextDelta {
                text: "I need your token.".into(),
            }),
        ];
        let tail = futures::stream::once(async move {
            while !release.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok(AgentEvent::Done {
                status: DoneStatus::Completed,
                result: None,
                error: None,
                session_id: Some("sess-secure".into()),
            })
        });
        Ok(futures::stream::iter(opening).chain(tail).boxed())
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

fn entries(core: &EngineCore, chat: &str) -> Vec<SessionMessageEntry> {
    core.doc_host
        .open(chat)
        .ok()
        .and_then(|h| h.doc().read_entries().ok())
        .unwrap_or_default()
}

struct Fixture {
    core: EngineCore,
    release: Arc<AtomicBool>,
    workspace: tempfile::TempDir,
    _data: tempfile::TempDir,
    data_dir: std::path::PathBuf,
}

async fn fixture(chat: &str) -> Fixture {
    captured_logs();
    let data = tempfile::tempdir().expect("tempdir");
    let data_dir = data.path().join("data");
    let workspace = tempfile::tempdir().expect("workspace");
    let release = Arc::new(AtomicBool::new(false));
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(HeldTurnHarness {
        release: release.clone(),
    }));
    let core = EngineCore::assemble(&data_dir, Arc::new(registry), HarnessId::Mock, None)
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
        data_dir,
    }
}

async fn start_turn(f: &Fixture, chat: &str) {
    f.release.store(false, Ordering::SeqCst);
    f.core
        .doc_host
        .queue_command(
            chat,
            SessionCommandPayload::Run {
                request: RunRequest {
                    env: Default::default(),
                    prompt: "set up the deploy key".into(),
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

fn message_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!("msg-secure-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

fn request(chat: &str) -> Value {
    json!({
        "chatId": chat,
        "label": "Deploy token",
        "prompt": "The deploy script reads it from the environment.",
        "envVar": "API_TOKEN",
        "envFile": ".env.local",
        // Proves the value was injected without putting it in the command.
        "command": format!("test \"${{#API_TOKEN}}\" -eq {}", SECRET.len()),
    })
}

/// The next non-empty prompt list from `WatchSecureInput`.
async fn next_prompt(rx: &mut tokio::sync::mpsc::Receiver<Value>) -> Value {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("a prompt frame")
            .expect("stream open");
        if let Some(first) = frame.as_array().and_then(|a| a.first()) {
            return first.clone();
        }
    }
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

/// The log lines that quote `needle`, cut short of it.
fn log_lines_containing(logs: &[u8], needle: &str) -> Vec<String> {
    String::from_utf8_lossy(logs)
        .lines()
        .filter_map(|line| line.split_once(needle))
        .map(|(before, _)| before.chars().take(240).collect())
        .collect()
}

fn files_containing(root: &Path, needle: &str) -> Vec<std::path::PathBuf> {
    let mut hits = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if std::fs::read(&path).is_ok_and(|bytes| contains(&bytes, needle)) {
                hits.push(path);
            }
        }
    }
    hits
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_secret_reaches_its_destination_and_nothing_else() {
    if !crate::support::in_own_process("secure_input::a_secret_reaches_its_destination_and_nothing_else") {
        return;
    }
    const CHAT: &str = "chat-secure";
    let f = fixture(CHAT).await;
    let client = zeron_rpc::memory_client(f.core.rpc_service());
    let mut prompts = client
        .subscribe(methods::WATCH_SECURE_INPUT, json!({}))
        .await
        .expect("WatchSecureInput");

    // No live turn: nothing is waiting to receive it.
    let refused = client.call(methods::SECURE_INPUT, request(CHAT)).await;
    assert!(refused.is_err(), "{refused:?}");

    start_turn(&f, CHAT).await;

    // The user declines: the agent is told, and nothing is written.
    let asking = {
        let client = zeron_rpc::memory_client(f.core.rpc_service());
        tokio::spawn(async move { client.call(methods::SECURE_INPUT, request(CHAT)).await })
    };
    let prompt = next_prompt(&mut prompts).await;
    let request_id = prompt["requestId"].as_str().expect("requestId").to_owned();
    assert_eq!(prompt["chatId"], CHAT);
    assert_eq!(prompt["label"], "Deploy token");
    assert!(
        prompt["actions"].as_str().unwrap().contains(".env.local"),
        "{prompt}"
    );
    let declined = client
        .call(
            methods::SUBMIT_SECURE_INPUT,
            json!({ "chatId": CHAT, "requestId": request_id, "declined": true }),
        )
        .await
        .expect("decline");
    assert_eq!(declined["accepted"], true);
    let err = asking.await.unwrap().expect_err("a declined request fails");
    assert!(err.to_string().contains("declined"), "{err}");
    assert!(!f.workspace.path().join(".env.local").exists());

    // The user answers.
    let asking = {
        let client = zeron_rpc::memory_client(f.core.rpc_service());
        tokio::spawn(async move { client.call(methods::SECURE_INPUT, request(CHAT)).await })
    };
    let prompt = next_prompt(&mut prompts).await;
    let request_id = prompt["requestId"].as_str().expect("requestId").to_owned();
    let misaddressed = client
        .call(
            methods::SUBMIT_SECURE_INPUT,
            json!({ "chatId": "another-chat", "requestId": request_id, "secret": SECRET }),
        )
        .await
        .expect("misaddressed submit");
    assert_eq!(
        misaddressed["accepted"], false,
        "a request answers only its own chat"
    );
    let accepted = client
        .call(
            methods::SUBMIT_SECURE_INPUT,
            json!({ "chatId": CHAT, "requestId": request_id, "secret": SECRET }),
        )
        .await
        .expect("submit");
    assert_eq!(accepted["accepted"], true);
    let result = asking.await.unwrap().expect("SecureInput result");
    assert!(
        result["envFile"].as_str().unwrap().ends_with(".env.local"),
        "{result}"
    );
    assert_eq!(
        result["command"]["exitCode"], 0,
        "the command saw the value"
    );
    assert!(!result.to_string().contains(SECRET), "{result}");
    let written = std::fs::read_to_string(f.workspace.path().join(".env.local")).unwrap();
    assert_eq!(written, format!("API_TOKEN=\"{SECRET}\"\n"));

    // Answered requests leave the list.
    let listed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let frame = prompts.recv().await.expect("stream open");
            if frame.as_array().is_some_and(Vec::is_empty) {
                return frame;
            }
        }
    })
    .await
    .expect("the list empties");
    assert_eq!(listed, json!([]));

    f.release.store(true, Ordering::SeqCst);
    wait_for(
        || {
            entries(&f.core, CHAT).iter().any(|e| {
                e.role == MessageRole::Assistant && e.status == Some(MessageStatus::Complete)
            })
        },
        "the turn to end",
    )
    .await;

    let transcript = serde_json::to_string(&entries(&f.core, CHAT)).unwrap();
    assert!(!transcript.contains(SECRET), "secret in the transcript");
    let row = serde_json::to_string(&f.core.workspace.chat(CHAT).unwrap()).unwrap();
    assert!(!row.contains(SECRET), "secret in the registry row");

    f.core.shutdown().await;
    assert!(
        !files_containing(&f.data_dir, "I need your token.").is_empty(),
        "the scan must see what the turn persisted"
    );
    let leaked = files_containing(&f.data_dir, SECRET);
    assert!(leaked.is_empty(), "secret persisted in {leaked:?}");
    let logs = captured_logs().lock().unwrap().clone();
    assert!(!logs.is_empty(), "the log capture is live");
    let leaked = log_lines_containing(&logs, SECRET);
    assert!(leaked.is_empty(), "secret in the logs: {leaked:#?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_is_withdrawn_when_its_turn_ends() {
    if !crate::support::in_own_process("secure_input::a_request_is_withdrawn_when_its_turn_ends") {
        return;
    }
    const CHAT: &str = "chat-secure-ends";
    let f = fixture(CHAT).await;
    let client = zeron_rpc::memory_client(f.core.rpc_service());
    let mut prompts = client
        .subscribe(methods::WATCH_SECURE_INPUT, json!({}))
        .await
        .expect("WatchSecureInput");
    start_turn(&f, CHAT).await;

    let asking = {
        let client = zeron_rpc::memory_client(f.core.rpc_service());
        tokio::spawn(async move { client.call(methods::SECURE_INPUT, request(CHAT)).await })
    };
    let prompt = next_prompt(&mut prompts).await;
    let request_id = prompt["requestId"].as_str().unwrap().to_owned();

    f.release.store(true, Ordering::SeqCst);
    let err = tokio::time::timeout(Duration::from_secs(10), asking)
        .await
        .expect("the request gives up")
        .unwrap()
        .expect_err("no answer once the turn is over");
    assert!(err.to_string().contains("turn ended"), "{err}");

    let late = client
        .call(
            methods::SUBMIT_SECURE_INPUT,
            json!({ "chatId": CHAT, "requestId": request_id, "secret": SECRET }),
        )
        .await
        .expect("late submit");
    assert_eq!(late["accepted"], false, "nothing is waiting any more");
    assert!(!f.workspace.path().join(".env.local").exists());
    f.core.shutdown().await;
}

/// The desktop app or phone showing a chat another device hosts: its own
/// engine lists nothing, so it follows and answers on the host, through the
/// host's relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_viewport_on_another_device_answers_through_the_host() {
    if !crate::support::in_own_process(
        "secure_input::a_viewport_on_another_device_answers_through_the_host",
    ) {
        return;
    }
    const CHAT: &str = "chat-secure-remote";
    let (relay_url, relay) = crate::support::voice_relay::fake_device_room().await;
    let host = fixture(CHAT).await;
    let _host_relay = host.core.start_host_relay(&relay_url);
    let host_id = host.core.device_id.clone();

    let viewer_dir = tempfile::tempdir().expect("tempdir");
    let viewer_data = viewer_dir.path().join("data");
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(HeldTurnHarness {
        release: Arc::new(AtomicBool::new(true)),
    }));
    let viewer = EngineCore::assemble(&viewer_data, Arc::new(registry), HarnessId::Mock, None)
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

    let mut own = client
        .subscribe(methods::WATCH_SECURE_INPUT, json!({}))
        .await
        .expect("the viewer's own WatchSecureInput");
    let mut hosted = client
        .subscribe(
            methods::WATCH_SECURE_INPUT,
            json!({ "targetDeviceId": host_id }),
        )
        .await
        .expect("the host's WatchSecureInput");

    start_turn(&host, CHAT).await;
    let asking = {
        let client = zeron_rpc::memory_client(host.core.rpc_service());
        tokio::spawn(async move { client.call(methods::SECURE_INPUT, request(CHAT)).await })
    };
    let prompt = next_prompt(&mut hosted).await;
    let request_id = prompt["requestId"].as_str().expect("requestId").to_owned();
    assert_eq!(prompt["chatId"], CHAT);
    assert_eq!(prompt["label"], "Deploy token");

    // The request waits on the host alone: the viewer's engine neither lists
    // it nor can answer it.
    assert_eq!(own.recv().await, Some(json!([])));
    assert!(
        own.try_recv().is_err(),
        "the viewer's engine listed a request"
    );
    let unaddressed = client
        .call(
            methods::SUBMIT_SECURE_INPUT,
            json!({ "chatId": CHAT, "requestId": request_id, "secret": SECRET }),
        )
        .await
        .expect("unaddressed submit");
    assert_eq!(unaddressed["accepted"], false);
    assert!(!host.workspace.path().join(".env.local").exists());

    let accepted = client
        .call(
            methods::SUBMIT_SECURE_INPUT,
            json!({
                "chatId": CHAT,
                "requestId": request_id,
                "secret": SECRET,
                "targetDeviceId": host_id,
            }),
        )
        .await
        .expect("submit through the host");
    assert_eq!(accepted["accepted"], true);
    let result = asking.await.unwrap().expect("SecureInput result");
    assert_eq!(
        result["command"]["exitCode"], 0,
        "the host's command saw it"
    );
    assert!(!result.to_string().contains(SECRET), "{result}");
    let written = std::fs::read_to_string(host.workspace.path().join(".env.local")).unwrap();
    assert_eq!(written, format!("API_TOKEN=\"{SECRET}\"\n"));

    // The answered request leaves the forwarded list too.
    tokio::time::timeout(Duration::from_secs(5), async {
        while hosted.recv().await.expect("stream open") != json!([]) {}
    })
    .await
    .expect("the forwarded list empties");

    host.release.store(true, Ordering::SeqCst);
    wait_for(
        || !host.core.sessions.turn_in_flight(CHAT),
        "the turn to end",
    )
    .await;
    drop((own, hosted));
    viewer.shutdown().await;
    host.core.shutdown().await;
    relay.abort();

    for dir in [&viewer_data, &host.data_dir] {
        let leaked = files_containing(dir, SECRET);
        assert!(leaked.is_empty(), "secret persisted in {leaked:?}");
    }
    let logs = captured_logs().lock().unwrap().clone();
    assert!(!logs.is_empty(), "the log capture is live");
    // Crossing a socket adds one logger this test cannot hold to the rule: at
    // TRACE, tungstenite prints every message it receives, whole. This
    // capture is its own subscriber and takes everything; the app's
    // (`init_logging`) never lets tungstenite's trace through, whatever
    // RUST_LOG says. Everything else is searched.
    let leaked: Vec<String> = log_lines_containing(&logs, SECRET)
        .into_iter()
        .filter(|line| !line.contains(" TRACE tungstenite::"))
        .collect();
    assert!(leaked.is_empty(), "secret in the logs: {leaked:#?}");
}
