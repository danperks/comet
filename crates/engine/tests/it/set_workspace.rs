//! SetChatWorkspace: move a chat into a project (existing or created) and/or
//! folder on its host. Home chats leave Home. The turn that calls it keeps
//! running where it started; the next turn runs in the new folder with a fresh
//! harness conversation (resume is cwd-scoped, as after `setChatCwd`).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::BoxStream;
use serde_json::json;
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_harness::{Harness, HarnessError, RunControls};
use zeron_proto::{
    AgentEvent, DoneStatus, HarnessId, Model, ReasoningLevel, RunRequest, SandboxLevel,
    SessionStatus, SteeringMode,
};
use zeron_rpc::methods;

fn assemble(dir: &std::path::Path) -> EngineCore {
    std::fs::create_dir_all(dir).expect("data dir");
    EngineCore::assemble(dir, Arc::new(HarnessRegistry::new()), HarnessId::Mock, None)
        .expect("engine assembles")
}

/// A project-less chat: cwd `~`, no space.
async fn create_home_chat(client: &zeron_rpc::RpcClient, device_id: &str, chat_id: &str) {
    client
        .call(
            methods::MUTATE,
            json!({ "op": "createChat", "chatId": chat_id, "deviceId": device_id }),
        )
        .await
        .expect("create home chat");
}

async fn create_space(client: &zeron_rpc::RpcClient, id: &str, device: &str, path: &str) {
    client
        .call(
            methods::MUTATE,
            json!({
                "op": "createSpace",
                "spaceId": id,
                "deviceId": device,
                "path": path,
                "name": format!("Name of {id}"),
            }),
        )
        .await
        .expect("create space");
}

fn canonical(path: &std::path::Path) -> String {
    std::fs::canonicalize(path)
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_home_chat_moves_into_a_new_project() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let folder = tmp.path().join("my-repo");
    std::fs::create_dir_all(&folder).unwrap();

    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());
    create_home_chat(&client, &core.device_id, "chat-home").await;
    assert_eq!(
        core.workspace.chat("chat-home").unwrap().unwrap().space_id,
        None
    );
    let spaces_before = core.workspace.read_spaces().unwrap().len();

    let result = client
        .call(
            methods::SET_CHAT_WORKSPACE,
            json!({ "chatId": "chat-home", "path": folder.to_string_lossy() }),
        )
        .await
        .expect("set_workspace");
    assert_eq!(result["created"], true);
    assert_eq!(result["name"], "my-repo");
    let space_id = result["spaceId"].as_str().expect("spaceId");
    let cwd = canonical(&folder);
    assert_eq!(result["cwd"], cwd.as_str());

    let chat = core.workspace.chat("chat-home").unwrap().unwrap();
    assert_eq!(chat.space_id.as_deref(), Some(space_id));
    assert_eq!(chat.cwd.as_deref(), Some(cwd.as_str()));
    let spaces = core.workspace.read_spaces().unwrap();
    assert_eq!(spaces.len(), spaces_before + 1);
    assert!(spaces.iter().any(|s| s.id == space_id && s.path == cwd));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_existing_project_is_bound_not_duplicated() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let folder = tmp.path().join("existing");
    std::fs::create_dir_all(&folder).unwrap();

    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());
    create_space(
        &client,
        "space-existing",
        &core.device_id,
        &canonical(&folder),
    )
    .await;
    create_home_chat(&client, &core.device_id, "chat-home").await;
    let spaces_before = core.workspace.read_spaces().unwrap().len();

    let result = client
        .call(
            methods::SET_CHAT_WORKSPACE,
            json!({ "chatId": "chat-home", "path": folder.to_string_lossy() }),
        )
        .await
        .expect("set_workspace");
    assert_eq!(result["created"], false);
    assert_eq!(result["spaceId"], "space-existing");
    assert_eq!(result["name"], "Name of space-existing");
    assert_eq!(
        core.workspace.read_spaces().unwrap().len(),
        spaces_before,
        "must not mint a duplicate project"
    );
    let chat = core.workspace.chat("chat-home").unwrap().unwrap();
    assert_eq!(chat.space_id.as_deref(), Some("space-existing"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_project_id_binds_and_keeps_a_folder_inside_it() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("proj");
    let inner = root.join("crates");
    let outside = tmp.path().join("elsewhere");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());
    create_space(&client, "space-proj", &core.device_id, &canonical(&root)).await;
    create_home_chat(&client, &core.device_id, "chat-home").await;

    let result = client
        .call(
            methods::SET_CHAT_WORKSPACE,
            json!({
                "chatId": "chat-home",
                "spaceId": "space-proj",
                "path": inner.to_string_lossy(),
            }),
        )
        .await
        .expect("set_workspace");
    assert_eq!(result["created"], false);
    assert_eq!(result["spaceId"], "space-proj");
    assert_eq!(result["cwd"], canonical(&inner).as_str());

    // A folder outside the named project falls back to the project root.
    let result = client
        .call(
            methods::SET_CHAT_WORKSPACE,
            json!({
                "chatId": "chat-home",
                "spaceId": "space-proj",
                "path": outside.to_string_lossy(),
            }),
        )
        .await
        .expect("set_workspace");
    assert_eq!(result["cwd"], canonical(&root).as_str());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bad_targets_are_refused_and_leave_the_chat_alone() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let file = tmp.path().join("not-a-dir.txt");
    std::fs::write(&file, "x").unwrap();
    let theirs = tmp.path().join("theirs");
    std::fs::create_dir_all(&theirs).unwrap();

    let core = assemble(&tmp.path().join("data"));
    let client = zeron_rpc::memory_client(core.rpc_service());
    create_home_chat(&client, &core.device_id, "chat-home").await;
    create_space(&client, "space-other", "other-device", &canonical(&theirs)).await;
    let before = core.workspace.chat("chat-home").unwrap().unwrap();

    let missing = tmp.path().join("missing-dir");
    for (params, why) in [
        (json!({ "path": "relative/path" }), "relative path"),
        (json!({ "path": "/tmp/foo/../bar" }), ".."),
        (json!({ "path": missing.to_string_lossy() }), "missing dir"),
        (json!({ "path": file.to_string_lossy() }), "a file"),
        (json!({}), "no target"),
        (json!({ "spaceId": "nope" }), "unknown project"),
        (
            json!({ "spaceId": "space-other" }),
            "another device's project",
        ),
    ] {
        let mut params = params;
        params["chatId"] = json!("chat-home");
        let err = client.call(methods::SET_CHAT_WORKSPACE, params).await;
        assert!(err.is_err(), "{why} must fail: {err:?}");
    }
    let err = client
        .call(
            methods::SET_CHAT_WORKSPACE,
            json!({ "chatId": "no-such-chat", "path": tmp.path().to_string_lossy() }),
        )
        .await;
    assert!(err.is_err(), "unknown chat must fail");

    let after = core.workspace.chat("chat-home").unwrap().unwrap();
    assert_eq!(after.space_id, before.space_id);
    assert_eq!(after.cwd, before.cwd);
}

/// What the engine asked the harness to run.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Turn {
    cwd: String,
    resume: Option<String>,
}

/// Records every turn and holds it open until interrupted or released: the
/// shape of an agent sitting in a tool call.
struct RecordingHarness {
    turns: Arc<Mutex<Vec<Turn>>>,
    finish: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl Harness for RecordingHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Mock
    }
    fn display_name(&self) -> &str {
        "Recording"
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
        let mine = request.prompt.starts_with("turn");
        if mine {
            self.turns.lock().unwrap().push(Turn {
                cwd: request.cwd.clone(),
                resume: request.resume.clone(),
            });
        }
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<AgentEvent, HarnessError>>(16);
        let token = controls.interrupt.clone();
        let mailbox = controls.steering;
        let cwd = request.cwd.clone();
        let finish = self.finish.clone();
        tokio::spawn(async move {
            let _mailbox = mailbox;
            let _ = tx
                .send(Ok(AgentEvent::SessionStarted {
                    harness: HarnessId::Mock,
                    model: "mock-1".into(),
                    tools: vec![],
                    cwd,
                    session_id: "hs-1".into(),
                    assistant_message_id: "a-1".into(),
                }))
                .await;
            let _ = tx
                .send(Ok(AgentEvent::TextDelta {
                    text: "working".into(),
                }))
                .await;
            // Anything but the test's own turns (the auto-titler) settles
            // at once so it cannot hold a session open.
            let status = if mine {
                tokio::select! {
                    () = token.cancelled() => DoneStatus::Interrupted,
                    () = finish.notified() => DoneStatus::Completed,
                }
            } else {
                DoneStatus::Completed
            };
            let _ = tx
                .send(Ok(AgentEvent::Done {
                    status,
                    result: None,
                    error: None,
                    session_id: Some("hs-1".into()),
                }))
                .await;
        });
        Ok(
            futures::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|e| (e, rx)) })
                .boxed(),
        )
    }
}

fn run_request(prompt: &str, cwd: &str) -> RunRequest {
    RunRequest {
        env: Default::default(),
        prompt: prompt.into(),
        harness: None,
        model: None,
        reasoning: None,
        model_options: Default::default(),
        cwd: cwd.into(),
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
    }
}

async fn wait_for(mut cond: impl FnMut() -> bool, what: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !cond() {
        assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The agent calls `set_workspace` from inside a turn. That turn must survive
/// (the tool result is what it is waiting on); the move lands on the NEXT
/// turn, which replaces the child bound to the old folder with a fresh one in
/// the new folder.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_workspace_mid_turn_keeps_the_turn_and_moves_the_next_one() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let old = tmp.path().join("old-space");
    let new = tmp.path().join("new-space");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    let old_cwd = canonical(&old);
    let new_cwd = canonical(&new);

    let turns = Arc::new(Mutex::new(Vec::new()));
    let finish = Arc::new(tokio::sync::Notify::new());
    let registry = HarnessRegistry::new();
    registry.register(Arc::new(RecordingHarness {
        turns: turns.clone(),
        finish: finish.clone(),
    }));
    let data = tmp.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let core = EngineCore::assemble(&data, Arc::new(registry), HarnessId::Mock, None)
        .expect("engine assembles");
    let client = zeron_rpc::memory_client(core.rpc_service());
    create_home_chat(&client, &core.device_id, "chat-live").await;
    core.workspace
        .rename_chat("chat-live", "Pre-titled")
        .expect("rename");

    let first = core
        .sessions
        .dispatch(
            "chat-live",
            HarnessId::Mock,
            run_request("turn one", &old_cwd),
            Some("m-1".into()),
        )
        .await
        .expect("first dispatch");
    wait_for(
        || {
            core.sessions.session_status("chat-live").map(|s| s.status)
                == Some(SessionStatus::Working)
        },
        "the first turn to go live",
    )
    .await;

    client
        .call(
            methods::SET_CHAT_WORKSPACE,
            json!({ "chatId": "chat-live", "path": new.to_string_lossy() }),
        )
        .await
        .expect("set_workspace");

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        core.sessions.session_status("chat-live").map(|s| s.status),
        Some(SessionStatus::Working),
        "set_workspace must not interrupt the turn that called it"
    );
    assert_eq!(
        core.sessions.last_request("chat-live").map(|r| r.cwd),
        Some(new_cwd.clone()),
        "engine-built turns (steer fallbacks, wakes) must use the new folder"
    );

    finish.notify_waiters();
    wait_for(
        || {
            core.sessions
                .session_status("chat-live")
                .is_none_or(|s| s.status != SessionStatus::Working)
        },
        "the first turn to settle",
    )
    .await;

    let second = core
        .sessions
        .dispatch(
            "chat-live",
            HarnessId::Mock,
            run_request("turn two", &new_cwd),
            Some("m-2".into()),
        )
        .await
        .expect("second dispatch");
    assert_ne!(second, first, "a moved chat must not reuse its run");
    wait_for(|| turns.lock().unwrap().len() == 2, "the second turn").await;
    let turns = turns.lock().unwrap().clone();
    assert_eq!(turns[0].cwd, old_cwd);
    assert_eq!(
        turns[1],
        Turn {
            cwd: new_cwd,
            resume: None,
        },
        "the next turn runs in the new folder, as a fresh harness conversation"
    );
}
