//! Imported chats keep the state their provider actually recorded, and a
//! provider with no state at all lands as read history rather than a wall of
//! green "ready for you" dots.

use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use zeron_engine::transcript_import::{
    ChatLoader, ImportSource, ImportedState, Lifecycle, ReadState, ScannedChat, apply_import,
    imported_chat_id,
};
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_proto::{ChatIndicator, HarnessId, Session, view::display_status};

const LONG_AGO: i64 = 1_783_000_000_000;

fn assemble(dir: &Path) -> EngineCore {
    std::fs::create_dir_all(dir).expect("data dir");
    EngineCore::assemble(dir, Arc::new(HarnessRegistry::new()), HarnessId::Mock, None)
        .expect("engine assembles")
}

/// A transcript whose last turn ended the way `status` says.
fn transcript(dir: &Path, name: &str, status: Option<&str>) -> std::path::PathBuf {
    let path = dir.join(format!("{name}.jsonl"));
    let mut body = String::from(
        r#"{"role":"user","message":{"content":[{"type":"text","text":"Fix the sidebar"}]}}
{"role":"assistant","message":{"content":[{"type":"text","text":"Done."}]}}
"#,
    );
    if let Some(status) = status {
        body.push_str(&format!(
            "{{\"type\":\"turn_ended\",\"status\":\"{status}\"}}\n"
        ));
    }
    std::fs::write(&path, body).expect("write transcript");
    path
}

fn scan_of(
    dir: &Path,
    foreign_id: &str,
    activity_ms: i64,
    turn_status: Option<&str>,
    state: ImportedState,
) -> ScannedChat {
    ScannedChat {
        foreign_id: foreign_id.into(),
        title: Some(foreign_id.into()),
        cwd: None,
        created_ms: Some(activity_ms - 1000),
        activity_ms,
        loader: ChatLoader::Jsonl {
            path: transcript(dir, foreign_id, turn_status),
        },
        state,
    }
}

fn import_one(core: &EngineCore, scan: ScannedChat) -> String {
    let foreign_id = scan.foreign_id.clone();
    let result = apply_import(
        &core.workspace,
        &core.doc_host,
        &core.uploads,
        ImportSource::CursorIde,
        &[scan],
        None,
    );
    assert_eq!(result.imported, 1, "{result:?}");
    imported_chat_id(
        core.doc_host.device_id(),
        ImportSource::CursorIde,
        &foreign_id,
    )
}

/// What the sidebar would paint for this chat right now.
fn indicator(core: &EngineCore, chat_id: &str) -> ChatIndicator {
    let chat = core
        .workspace
        .chat(chat_id)
        .expect("read chat")
        .expect("chat exists");
    let session = core
        .workspace
        .read_sessions()
        .expect("read sessions")
        .into_iter()
        .find(|s: &Session| s.chat_id == chat_id);
    display_status(&chat, session.as_ref(), Utc::now())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn historical_import_with_no_provider_state_is_read_and_quiet() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let chat_id = import_one(
        &core,
        scan_of(
            tmp.path(),
            "no-state",
            LONG_AGO,
            Some("success"),
            ImportedState::default(),
        ),
    );

    let chat = core.workspace.chat(&chat_id).unwrap().unwrap();
    assert!(
        !chat.unseen(),
        "unknown read state must import as read, not as a green attention dot"
    );
    assert_eq!(
        chat.last_seen_at,
        DateTime::<Utc>::from_timestamp_millis(LONG_AGO),
        "seen marker is stamped at the chat's own last activity, not now"
    );
    assert!(!chat.archived);
    assert_eq!(indicator(&core, &chat_id), ChatIndicator::Idle);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_provider_unread_flag_survives_the_import() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let chat_id = import_one(
        &core,
        scan_of(
            tmp.path(),
            "unread",
            LONG_AGO,
            Some("success"),
            ImportedState::read(ReadState::Unread),
        ),
    );

    let chat = core.workspace.chat(&chat_id).unwrap().unwrap();
    assert!(chat.unseen());
    assert_eq!(chat.last_seen_at, None);
    assert_eq!(indicator(&core, &chat_id), ChatIndicator::Completed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_run_imports_as_working_or_awaiting() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let now = Utc::now().timestamp_millis();

    for (name, lifecycle, want) in [
        ("running", Lifecycle::Running, ChatIndicator::Working),
        ("waiting", Lifecycle::Waiting, ChatIndicator::AwaitingInput),
        ("failed", Lifecycle::Failed, ChatIndicator::Errored),
    ] {
        let chat_id = import_one(
            &core,
            scan_of(
                tmp.path(),
                name,
                now,
                None,
                ImportedState::lifecycle(lifecycle),
            ),
        );
        assert_eq!(indicator(&core, &chat_id), want, "{name}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_months_old_run_state_does_not_become_a_permanent_dot() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));

    for (name, lifecycle) in [
        ("stale-running", Lifecycle::Running),
        ("stale-waiting", Lifecycle::Waiting),
        ("stale-failed", Lifecycle::Failed),
    ] {
        let chat_id = import_one(
            &core,
            scan_of(
                tmp.path(),
                name,
                LONG_AGO,
                None,
                ImportedState::lifecycle(lifecycle),
            ),
        );
        assert_eq!(indicator(&core, &chat_id), ChatIndicator::Idle, "{name}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_transcripts_last_turn_supplies_the_lifecycle() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));

    // Every terminal outcome is history: none of them should nag.
    for name in ["success", "error", "aborted"] {
        let chat_id = import_one(
            &core,
            scan_of(
                tmp.path(),
                name,
                LONG_AGO,
                Some(name),
                ImportedState::default(),
            ),
        );
        assert_eq!(indicator(&core, &chat_id), ChatIndicator::Idle, "{name}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_archived_provider_chat_imports_archived() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let chat_id = import_one(
        &core,
        scan_of(
            tmp.path(),
            "archived",
            LONG_AGO,
            Some("success"),
            ImportedState::default().with_archived(true),
        ),
    );
    assert!(core.workspace.chat(&chat_id).unwrap().unwrap().archived);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rescan_never_drags_a_read_chat_back_to_unread() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let scan = scan_of(
        tmp.path(),
        "rescan",
        LONG_AGO,
        Some("success"),
        // The provider still calls it unread; the user has since read it here.
        ImportedState::read(ReadState::Unread),
    );
    let chat_id = import_one(&core, scan.clone());
    assert!(core.workspace.chat(&chat_id).unwrap().unwrap().unseen());

    let read_at = Utc::now();
    core.workspace
        .mark_chat_seen(&chat_id, read_at)
        .expect("local read");

    let second = apply_import(
        &core.workspace,
        &core.doc_host,
        &core.uploads,
        ImportSource::CursorIde,
        &[scan],
        None,
    );
    assert_eq!(second.imported, 0);
    assert_eq!(second.skipped, 1);
    let chat = core.workspace.chat(&chat_id).unwrap().unwrap();
    assert!(!chat.unseen(), "local read survives the rescan");
    assert!(
        chat.last_seen_at
            .is_some_and(|at| at >= read_at - TimeDelta::seconds(1)),
        "{:?}",
        chat.last_seen_at
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bulk_history_import_leaves_no_attention_dots() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let scans: Vec<ScannedChat> = (0..12)
        .map(|i| {
            scan_of(
                tmp.path(),
                &format!("bulk-{i}"),
                LONG_AGO + i * 1000,
                Some(if i % 3 == 0 { "error" } else { "success" }),
                ImportedState::default(),
            )
        })
        .collect();
    let result = apply_import(
        &core.workspace,
        &core.doc_host,
        &core.uploads,
        ImportSource::CursorIde,
        &scans,
        None,
    );
    assert_eq!(result.imported, 12, "{result:?}");
    let noisy: Vec<String> = core
        .workspace
        .read_chats()
        .unwrap()
        .into_iter()
        .filter(|c| c.unseen())
        .map(|c| c.id)
        .collect();
    assert!(noisy.is_empty(), "{noisy:?}");
}
