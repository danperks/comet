//! Upstream stamps the engine's own MCP server onto every run
//! (`RunRequest.mcp`); `agent_mcp::filter` takes it off again when the kill
//! switch is set. Title runs never carry it either way.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;

use zeron_doc::SessionCommandPayload;
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_harness::{Harness, HarnessError, RunControls};
use zeron_proto::{
    AgentEvent, DoneStatus, HarnessId, McpServer, Model, ReasoningLevel, RunRequest, SandboxLevel,
    SteeringMode,
};

const IPC_PORT: u16 = 40123;

#[derive(Default)]
struct Seen {
    run: Mutex<Vec<Option<McpServer>>>,
    title: Mutex<Vec<Option<McpServer>>>,
}

/// Poses as Claude Code and records the `mcp` each request carries.
struct Recorder(Arc<Seen>);

fn events(text: &str) -> BoxStream<'static, Result<AgentEvent, HarnessError>> {
    futures::stream::iter(vec![
        Ok(AgentEvent::SessionStarted {
            harness: HarnessId::ClaudeCode,
            model: "m".into(),
            tools: vec![],
            cwd: "~".into(),
            session_id: "sess-1".into(),
            assistant_message_id: "a-1".into(),
        }),
        Ok(AgentEvent::TextDelta { text: text.into() }),
        Ok(AgentEvent::Done {
            status: DoneStatus::Completed,
            result: None,
            error: None,
            session_id: Some("sess-1".into()),
        }),
    ])
    .boxed()
}

#[async_trait]
impl Harness for Recorder {
    fn id(&self) -> HarnessId {
        HarnessId::ClaudeCode
    }
    fn display_name(&self) -> &str {
        "Recorder"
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
    async fn run_title(
        &self,
        request: RunRequest,
        _controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        self.0.title.lock().unwrap().push(request.mcp);
        Ok(events("A Title"))
    }
    async fn run(
        &self,
        request: RunRequest,
        _controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        self.0.run.lock().unwrap().push(request.mcp);
        Ok(events("ok"))
    }
}

async fn wait_for(mut predicate: impl FnMut() -> bool, what: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !predicate() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

async fn run_in_new_chat(core: &EngineCore, chat: &str) {
    let client = zeron_rpc::memory_client(core.rpc_service());
    client
        .call(
            zeron_rpc::methods::MUTATE,
            serde_json::json!({ "op": "createChat", "chatId": chat, "deviceId": core.device_id }),
        )
        .await
        .expect("createChat");
    core.doc_host
        .queue_command(
            chat,
            SessionCommandPayload::Run {
                request: RunRequest {
                    env: Default::default(),
                    prompt: "hello".into(),
                    harness: Some(HarnessId::ClaudeCode),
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
                message_id: format!("msg-{chat}"),
            },
        )
        .expect("queue run");
}

#[tokio::test(flavor = "multi_thread")]
async fn runs_carry_their_chat_until_the_kill_switch_is_set() {
    if !crate::support::in_own_process("agent_mcp::runs_carry_their_chat_until_the_kill_switch_is_set") {
        return;
    }
    // This test runs alone in its own process, so the process env is ours.
    unsafe { std::env::remove_var(zeron_engine::agent_mcp::KILL_SWITCH_ENV) };

    let tmp = tempfile::tempdir().unwrap();
    let seen = Arc::new(Seen::default());
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(Recorder(seen.clone())));
    let core = EngineCore::assemble(
        &tmp.path().join("data"),
        Arc::new(registry),
        HarnessId::ClaudeCode,
        None,
    )
    .expect("engine core assembles");
    core.sessions.set_ipc_port(IPC_PORT);

    run_in_new_chat(&core, "chat-injected").await;
    wait_for(|| seen.run.lock().unwrap().len() == 1, "the first run").await;
    wait_for(|| !seen.title.lock().unwrap().is_empty(), "the title run").await;
    let mcp = seen.run.lock().unwrap()[0]
        .clone()
        .expect("run carries mcp");
    assert_eq!(mcp.name, "zeron");
    assert_eq!(mcp.env["ZERON_CHAT_ID"], "chat-injected");
    assert_eq!(mcp.env["ZERON_DEVICE_ID"], core.device_id);
    assert_eq!(mcp.env["ZERON_IPC_PORT"], IPC_PORT.to_string());
    assert_eq!(seen.title.lock().unwrap()[0], None, "titles never get MCP");

    unsafe { std::env::set_var(zeron_engine::agent_mcp::KILL_SWITCH_ENV, "0") };
    run_in_new_chat(&core, "chat-killed").await;
    wait_for(|| seen.run.lock().unwrap().len() == 2, "the second run").await;
    assert_eq!(seen.run.lock().unwrap()[1], None, "kill switch strips it");

    core.shutdown().await;
}

/// How the scripted agent's MCP client treats the run's endpoint as its
/// session opens.
#[derive(Clone, Copy, Debug)]
enum McpClient {
    /// `initialize`, then `notifications/initialized`; it lists nothing
    /// until a prompt needs a tool (cursor-agent).
    Handshake,
    /// `initialize`, then `tools/list`, with no notification between.
    ListsUnannounced,
    /// Never reaches the endpoint.
    Silent,
}

/// A Cursor-style agent on the tools the engine serves: each `run()` opens
/// a session (its MCP client connecting to the run's endpoint first, with
/// the run's own token) and answers its prompt, then each steered message
/// in turn, until it is interrupted.
struct ServedSession {
    runs: Arc<std::sync::atomic::AtomicUsize>,
    client: McpClient,
}

/// One JSON-RPC message POSTed to the engine's MCP endpoint.
async fn mcp_post(http: &zeron_proto::McpHttp, message: serde_json::Value) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let token = http.bearer_token().expect("a bearer token");
    let (authority, path) = http
        .url
        .strip_prefix("http://")
        .and_then(|rest| rest.split_once('/'))
        .expect("an http url");
    let body = message.to_string();
    let mut stream = tokio::net::TcpStream::connect(authority).await.unwrap();
    let request = format!(
        "POST /{path} HTTP/1.1\r\nHost: {authority}\r\nAuthorization: Bearer {token}\r\n\
         Accept: application/json, text/event-stream\r\nContent-Type: application/json\r\n\
         Connection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).await.unwrap();
    assert!(raw.starts_with("HTTP/1.1 20"), "{raw}");
}

#[async_trait]
impl Harness for ServedSession {
    fn id(&self) -> HarnessId {
        HarnessId::Cursor
    }
    fn display_name(&self) -> &str {
        "Served cursor"
    }
    fn supports_steering(&self) -> bool {
        true
    }
    fn steering_mode(&self) -> SteeringMode {
        SteeringMode::TurnBoundary
    }
    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        &[]
    }
    fn deterministic_turn_end(&self) -> bool {
        true
    }
    fn connects_mcp_at_start(&self) -> bool {
        true
    }
    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        Ok(vec![])
    }
    async fn run(
        &self,
        request: RunRequest,
        controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        use serde_json::json;
        let run = self.runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let http = request
            .mcp
            .as_ref()
            .and_then(|mcp| mcp.http.clone())
            .expect("the engine serves this run's Zeron tools");
        let initialize = json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "Cursor", "version": "0" } },
        });
        match self.client {
            McpClient::Handshake => {
                mcp_post(&http, initialize).await;
                mcp_post(&http, json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;
            }
            McpClient::ListsUnannounced => {
                mcp_post(&http, initialize).await;
                mcp_post(&http, json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} })).await;
            }
            McpClient::Silent => {}
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let RunControls {
            mut steering,
            interrupt,
            ..
        } = controls;
        tokio::spawn(async move {
            let reply = |turn: usize| {
                let _ = tx.send(AgentEvent::TextDelta {
                    text: format!("run {run} turn {turn}"),
                });
                let _ = tx.send(AgentEvent::Done {
                    status: DoneStatus::Completed,
                    result: None,
                    error: None,
                    session_id: Some("sess-1".into()),
                });
            };
            let _ = tx.send(AgentEvent::SessionStarted {
                harness: HarnessId::Cursor,
                model: "scripted".into(),
                tools: vec![],
                cwd: "/tmp".into(),
                session_id: "sess-1".into(),
                assistant_message_id: "a".into(),
            });
            reply(1);
            let mut turn = 1;
            loop {
                tokio::select! {
                    _ = interrupt.cancelled() => return,
                    steer = steering.recv() => {
                        if steer.is_none() {
                            return;
                        }
                        turn += 1;
                        let _ = tx.send(AgentEvent::Steered {
                            assistant_message_id: None,
                            next_assistant_message_id: None,
                        });
                        reply(turn);
                    }
                }
            }
        });
        Ok(futures::stream::poll_fn(move |cx| rx.poll_recv(cx).map(|e| e.map(Ok))).boxed())
    }
}

/// The agent's side of the transcript: its replies, and the notices.
fn replies_and_notices(core: &EngineCore, chat: &str) -> (Vec<String>, Vec<String>) {
    use zeron_doc::{MessagePart, MessageRole};
    let parts = core
        .doc_host
        .open(chat)
        .unwrap()
        .doc()
        .read_entries()
        .unwrap()
        .into_iter()
        .filter(|entry| entry.role == MessageRole::Assistant)
        .flat_map(|entry| entry.parts);
    let (mut replies, mut notices) = (Vec::new(), Vec::new());
    for part in parts {
        match part {
            MessagePart::Text { text, .. } => replies.push(text),
            MessagePart::Error { message, .. } => notices.push(message),
            _ => {}
        }
    }
    (replies, notices)
}

/// Two turns of a Cursor-style session on served tools, the health check's
/// window passing between them: the runs it took, and the transcript.
async fn two_turns_across_the_window(client: McpClient) -> (usize, Vec<String>, Vec<String>) {
    const WINDOW: Duration = Duration::from_millis(150);
    const CHAT: &str = "chat-served";
    let tmp = tempfile::tempdir().unwrap();
    let runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(ServedSession {
        runs: runs.clone(),
        client,
    }));
    let core = EngineCore::assemble(
        &tmp.path().join("data"),
        Arc::new(registry),
        HarnessId::Cursor,
        None,
    )
    .expect("engine core assembles");
    core.sessions.set_ipc_port(IPC_PORT);
    core.sessions
        .serve_mcp_endpoint(core.rpc_service())
        .await
        .expect("the MCP endpoint");
    core.sessions.set_mcp_health_window(Some(WINDOW));
    zeron_rpc::memory_client(core.rpc_service())
        .call(
            zeron_rpc::methods::MUTATE,
            serde_json::json!({ "op": "createChat", "chatId": CHAT, "deviceId": core.device_id }),
        )
        .await
        .expect("createChat");
    for turn in 1..=2 {
        core.sessions
            .dispatch(
                CHAT,
                HarnessId::Cursor,
                RunRequest {
                    env: Default::default(),
                    prompt: "do the thing".into(),
                    harness: None,
                    model: Some("composer".into()),
                    reasoning: None,
                    model_options: Default::default(),
                    cwd: "/tmp".into(),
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
                None,
            )
            .await
            .expect("dispatch");
        wait_for(
            || {
                replies_and_notices(&core, CHAT).0.len() == turn
                    && core
                        .sessions
                        .session_status(CHAT)
                        .is_some_and(|s| s.status == zeron_proto::SessionStatus::Idle)
            },
            "the turn to complete",
        )
        .await;
        // Past the window, with the session parked.
        tokio::time::sleep(WINDOW * 3).await;
    }
    let (replies, notices) = replies_and_notices(&core, CHAT);
    let runs = runs.load(std::sync::atomic::Ordering::SeqCst);
    core.sessions.shutdown().await;
    (runs, replies, notices)
}

/// The engine restarts a session whose agent it does not hear connect to
/// Zeron's tools. Tools the engine serves itself said nothing, so every
/// Cursor CLI and Grok session was restarted after its window and then told
/// it had no Zeron tools. A session whose agent reaches the endpoint stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_on_served_tools_is_heard_from_and_not_restarted() {
    for client in [McpClient::Handshake, McpClient::ListsUnannounced] {
        let (runs, replies, notices) = two_turns_across_the_window(client).await;
        assert_eq!(runs, 1, "{client:?}: the session stays");
        assert_eq!(replies, ["run 1 turn 1", "run 1 turn 2"], "{client:?}");
        assert!(notices.is_empty(), "{client:?}: {notices:?}");
    }
    // The check is live here: one that never reaches the endpoint is replaced.
    let (runs, replies, _) = two_turns_across_the_window(McpClient::Silent).await;
    assert_eq!(runs, 2, "a session without the tools is replaced");
    assert_eq!(replies, ["run 1 turn 1", "run 2 turn 1"]);
}
