//! Real agents name their own sessions over ACP (`session_info_update`), and
//! the harness surfaces it as `AgentEvent::TitleChanged` before the turn ends.
//! Requires signed-in `cursor-agent` and `grok` CLIs.
//! cargo test -p zeron-harness --test real_acp_titles -- --ignored --nocapture

use std::time::Duration;

use futures::StreamExt;
use tokio::sync::{mpsc, oneshot};
use zeron_harness::cursor_source::{CursorSource, CursorSourceHarness};
use zeron_harness::{AcpHarness, CancellationToken, Harness, RunControls};
use zeron_proto::{AgentEvent, RunRequest, SandboxLevel};

async fn title_before_done(harness: &dyn Harness) -> String {
    let cwd = tempfile::tempdir().unwrap();
    let (_steer, steering) = mpsc::channel(8);
    let controls = RunControls {
        realtime: None,
        execution_lease: None,
        steering,
        interrupt: CancellationToken::new(),
        request_input: Box::new(|_| {
            let (tx, rx) = oneshot::channel();
            let _ = tx.send(Vec::new());
            rx
        }),
        turn: Default::default(),
    };
    let request = RunRequest {
        mcp: None,
        prompt: "What is the difference between a mutex and a semaphore? One sentence, no tools."
            .into(),
        harness: None,
        model: None,
        reasoning: None,
        model_options: serde_json::Map::new(),
        cwd: cwd.path().display().to_string(),
        sandbox: SandboxLevel::ReadOnly,
        auto_approve: false,
        attachments: Vec::new(),
        worktree: None,
        resume: None,
        env: Default::default(),
        access: Default::default(),
        extra_mcp: Vec::new(),
        plan: false,
        code_mode: false,
    };
    assert!(harness.emits_titles(&request));
    let mut stream = harness.run(request, controls).await.expect("agent starts");
    tokio::time::timeout(Duration::from_secs(180), async {
        let mut title = None;
        while let Some(event) = stream.next().await {
            match event.expect("event") {
                AgentEvent::TitleChanged { title: named } => title = Some(named),
                AgentEvent::Done { status, error, .. } => {
                    eprintln!("done: {status:?} {error:?}");
                    return title.expect("the agent named its session before Done");
                }
                _ => {}
            }
        }
        panic!("stream ended without Done");
    })
    .await
    .expect("turn finished in time")
}

#[tokio::test]
#[ignore = "drives the real grok CLI"]
async fn grok_names_its_session() {
    let title = title_before_done(&AcpHarness::grok()).await;
    eprintln!("grok title: {title}");
    assert!(!title.trim().is_empty());
}

/// The fallback when no agent title arrives: on the CLI source, Cursor's
/// title run goes to the SDK's tool-free title mode.
#[tokio::test]
#[ignore = "drives the real Cursor SDK"]
async fn cursor_cli_source_generates_titles_through_the_sdk() {
    zeron_harness::cursor_source::set_source(CursorSource::Cli);
    let cwd = tempfile::tempdir().unwrap();
    let (_steer, steering) = mpsc::channel(8);
    let controls = RunControls {
        realtime: None,
        execution_lease: None,
        steering,
        interrupt: CancellationToken::new(),
        request_input: Box::new(|_| {
            let (tx, rx) = oneshot::channel();
            let _ = tx.send(Vec::new());
            rx
        }),
        turn: Default::default(),
    };
    let request = RunRequest {
        mcp: None,
        prompt: format!(
            "{}\n\nSession request (JSON string):\n\"How do I rotate my AWS access keys?\"",
            zeron_harness::TITLE_INSTRUCTIONS
        ),
        harness: None,
        model: Some("gpt-5.4-mini[reasoning=medium]".into()),
        reasoning: None,
        model_options: serde_json::Map::new(),
        cwd: cwd.path().display().to_string(),
        sandbox: SandboxLevel::ReadOnly,
        auto_approve: false,
        attachments: Vec::new(),
        worktree: None,
        resume: None,
        env: Default::default(),
        access: Default::default(),
        extra_mcp: Vec::new(),
        plan: false,
        code_mode: false,
    };
    let mut stream = CursorSourceHarness::new()
        .run_title(request, controls)
        .await
        .expect("title run starts");
    let title = tokio::time::timeout(Duration::from_secs(120), async {
        let mut text = String::new();
        while let Some(event) = stream.next().await {
            match event.expect("event") {
                AgentEvent::TextDelta { text: delta } => text.push_str(&delta),
                AgentEvent::ToolCall { .. } => panic!("title run used a tool"),
                AgentEvent::Done { status, error, .. } => {
                    eprintln!("done: {status:?} {error:?}");
                    return text;
                }
                _ => {}
            }
        }
        panic!("stream ended without Done");
    })
    .await
    .expect("title run finished in time");
    eprintln!("generated title: {title}");
    assert!(!title.trim().is_empty());
}

#[tokio::test]
#[ignore = "drives the real cursor-agent CLI"]
async fn cursor_agent_names_its_session() {
    zeron_harness::cursor_source::set_source(CursorSource::Cli);
    let title = title_before_done(&CursorSourceHarness::new()).await;
    eprintln!("cursor-agent title: {title}");
    assert!(!title.trim().is_empty());
}
