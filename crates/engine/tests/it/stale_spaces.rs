//! Stale project cleanup: SpacesSync retires a project whose folder is gone
//! and keeps its chats, detached and archived.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use zeron_engine::{EngineCore, HarnessRegistry, SpaceKeptReason, SpaceRetirement};
use zeron_proto::{Session, SessionStatus};

fn assemble(dir: &Path) -> EngineCore {
    std::fs::create_dir_all(dir).expect("data dir");
    EngineCore::assemble(
        dir,
        Arc::new(HarnessRegistry::new()),
        zeron_proto::HarnessId::Mock,
        None,
    )
    .expect("engine assembles")
}

fn create_space(core: &EngineCore, id: &str, folder: &Path) {
    core.workspace
        .create_space(id, &core.device_id, &folder.to_string_lossy(), None, false)
        .expect("space row");
}

fn session(chat_id: &str, device_id: &str, status: SessionStatus) -> Session {
    Session {
        last_turn_outcome: None,
        terminal_activity: None,
        last_completed_turn: None,
        chat_id: chat_id.into(),
        device_id: device_id.into(),
        status,
        started_at: Some(Utc::now()),
        updated_at: Utc::now(),
        running_subagents: 0,
        background_tasks: Vec::new(),
        waiting: None,
        blocked_on_wait: false,
    }
}

/// Make `folder` a git repository, so SpacesSync's first check of it shows
/// on the space row (`gitDetected`).
fn init_repo(folder: &Path) {
    let init = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(folder)
        .status()
        .expect("git init");
    assert!(init.success());
}

async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while !done() {
        assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_project_whose_folder_is_gone_is_removed_and_its_chats_archived() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let gone = tmp.path().join("gone");
    let kept = tmp.path().join("kept");
    std::fs::create_dir_all(&gone).expect("folder");
    std::fs::create_dir_all(&kept).expect("folder");
    init_repo(&gone);

    let core = assemble(&tmp.path().join("data"));
    create_space(&core, "space-gone", &gone);
    create_space(&core, "space-kept", &kept);
    core.workspace
        .create_chat("chat-gone", Some("space-gone"), None, None, None)
        .expect("chat row");
    core.workspace
        .create_chat("chat-kept", Some("space-kept"), None, None, None)
        .expect("chat row");
    // Only a folder this engine has seen in place can be called gone.
    wait_until("the engine has checked the project folder", || {
        let spaces = core.workspace.read_spaces().expect("spaces");
        spaces
            .iter()
            .any(|s| s.id == "space-gone" && s.git_detected)
    })
    .await;

    std::fs::remove_dir_all(&gone).expect("delete folder");
    core.spaces_sync.set_stale_grace(Duration::ZERO);
    core.spaces_sync.reconcile_now().await;

    wait_until("the stale project is removed", || {
        let spaces = core.workspace.read_spaces().expect("spaces");
        !spaces.iter().any(|s| s.id == "space-gone")
    })
    .await;
    let spaces = core.workspace.read_spaces().expect("spaces");
    assert_eq!(
        spaces.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
        vec!["space-kept"]
    );
    let archived = core
        .workspace
        .chat("chat-gone")
        .expect("read")
        .expect("chat kept");
    assert_eq!(archived.space_id, None);
    assert!(archived.archived);
    assert_eq!(archived.cwd.as_deref(), Some(&*gone.to_string_lossy()));
    let untouched = core
        .workspace
        .chat("chat-kept")
        .expect("read")
        .expect("chat");
    assert_eq!(untouched.space_id.as_deref(), Some("space-kept"));
    assert!(!untouched.archived);

    // A later repair pass (orphan sweep included) leaves the archived chat.
    core.spaces_sync.reconcile_now().await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(core.workspace.chat("chat-gone").expect("read").is_some());
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_folder_is_kept_through_the_grace_period() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let gone = tmp.path().join("gone");
    let core = assemble(&tmp.path().join("data"));
    create_space(&core, "space-gone", &gone);

    core.spaces_sync.reconcile_now().await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        core.workspace
            .read_spaces()
            .expect("spaces")
            .iter()
            .any(|s| s.id == "space-gone"),
        "the default one-hour grace keeps a freshly missing folder"
    );
    core.shutdown().await;
}

/// A project whose folder was already missing when this engine first looked
/// (a data directory moved to another machine, a drive that is not plugged
/// in) says nothing about deletion, however long it stays missing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_folder_this_engine_never_saw_is_not_retired() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    create_space(&core, "space-elsewhere", &tmp.path().join("elsewhere"));
    core.workspace
        .create_chat("chat-elsewhere", Some("space-elsewhere"), None, None, None)
        .expect("chat row");

    core.spaces_sync.set_stale_grace(Duration::ZERO);
    for _ in 0..2 {
        core.spaces_sync.reconcile_now().await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
    }
    let spaces = core.workspace.read_spaces().expect("spaces");
    assert!(spaces.iter().any(|s| s.id == "space-elsewhere"));
    let chat = core
        .workspace
        .chat("chat-elsewhere")
        .expect("read")
        .expect("chat");
    assert_eq!(chat.space_id.as_deref(), Some("space-elsewhere"));
    assert!(!chat.archived);
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retirement_leaves_projects_with_foreign_or_active_chats() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let folder = tmp.path().join("gone");

    // Another device hosts one of its chats (a Cloud run, say).
    create_space(&core, "space-foreign", &folder);
    core.workspace
        .create_chat_hosted(
            "chat-foreign",
            Some("space-foreign"),
            None,
            Some("other-device"),
            None,
            None,
            None,
            None,
        )
        .expect("chat row");
    assert_eq!(
        core.workspace
            .retire_stale_space("space-foreign")
            .expect("retire"),
        SpaceRetirement::Kept(SpaceKeptReason::ForeignChats)
    );

    // One of its chats is mid-turn.
    create_space(&core, "space-active", &tmp.path().join("other"));
    core.workspace
        .create_chat("chat-active", Some("space-active"), None, None, None)
        .expect("chat row");
    core.workspace.record_session(&session(
        "chat-active",
        &core.device_id,
        SessionStatus::Working,
    ));
    assert_eq!(
        core.workspace
            .retire_stale_space("space-active")
            .expect("retire"),
        SpaceRetirement::Kept(SpaceKeptReason::ActiveChats)
    );
    core.workspace.record_session(&session(
        "chat-active",
        &core.device_id,
        SessionStatus::Idle,
    ));
    assert_eq!(
        core.workspace
            .retire_stale_space("space-active")
            .expect("retire"),
        SpaceRetirement::Retired(vec!["chat-active".into()])
    );
    assert_eq!(
        core.workspace
            .retire_stale_space("space-active")
            .expect("retire"),
        SpaceRetirement::Missing
    );
    core.shutdown().await;
}
