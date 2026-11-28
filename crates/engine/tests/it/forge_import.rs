//! Forge → Zeron workspace import: rows copied verbatim, transcripts re-written
//! into this schema in born-chat2 shape, uploads copied and re-pointed, and a
//! second run bringing nothing across twice.

use std::path::Path;
use std::sync::Arc;

use loro::{LoroDoc, LoroList, LoroMap};
use zeron_doc::{MessagePart, MessageRole, SessionDoc};
use zeron_engine::forge_import::{ForgeImportRequest, run};
use zeron_engine::{EngineCore, EngineProfile, HarnessId, default_registry};
use zeron_proto::ToolCall;

fn assemble(profile: EngineProfile) -> EngineCore {
    EngineCore::assemble_with_profile(profile, Arc::new(default_registry()), HarnessId::Mock, None)
        .expect("assemble profile")
}

fn push_map(list: &LoroList) -> LoroMap {
    list.push_container(LoroMap::new()).expect("push map")
}

fn message(messages: &LoroList, id: &str, role: &str, device: &str) -> LoroList {
    let entry = push_map(messages);
    entry.insert("id", id).unwrap();
    entry.insert("role", role).unwrap();
    entry.insert("createdAt", 1_790_000_000_000_i64).unwrap();
    entry.insert("deviceId", device).unwrap();
    entry.insert("status", "complete").unwrap();
    entry
        .insert_container("parts", LoroList::new())
        .expect("parts")
}

/// A transcript as Forge writes it: a user prompt with a file mention, then a
/// reply carrying a model tag, thinking, a Task call, and a captioned image.
fn forge_transcript(device: &str, uploads: &Path) -> Vec<u8> {
    let doc = LoroDoc::new();
    let messages = doc.get_list("messages");

    let prompt = message(&messages, "u1", "user", device);
    let text = push_map(&prompt);
    text.insert("id", "t0").unwrap();
    text.insert("kind", "text").unwrap();
    text.insert("text", "look at [a.rs](comet-file:/tmp/proj/a.rs)")
        .unwrap();

    let reply = message(&messages, "a1", "assistant", device);
    let tag = push_map(&reply);
    tag.insert("id", "model0").unwrap();
    tag.insert("kind", "tag").unwrap();
    tag.insert("tag", "model").unwrap();
    tag.insert("text", "Cursor Grok 4.6").unwrap();
    let thinking = push_map(&reply);
    thinking.insert("id", "th0").unwrap();
    thinking.insert("kind", "thinking").unwrap();
    thinking
        .insert("text", "the test races the watcher")
        .unwrap();
    let task = push_map(&reply);
    task.insert("id", "tc0").unwrap();
    task.insert("kind", "tool").unwrap();
    task.insert("isError", false).unwrap();
    let call = task.insert_container("call", LoroMap::new()).expect("call");
    call.insert("kind", "task").unwrap();
    call.insert("description", "Scout the repo").unwrap();
    let image = push_map(&reply);
    image.insert("id", "img0").unwrap();
    image.insert("kind", "image").unwrap();
    image.insert("mimeType", "image/png").unwrap();
    let shot = uploads.join("shown-ab-shot.png");
    image.insert("path", shot.display().to_string()).unwrap();
    image.insert("text", "The flaky run").unwrap();

    doc.commit();
    doc.export(loro::ExportMode::Snapshot).expect("export")
}

/// A Forge data dir: one space, a chat with a Forge-shaped transcript, an
/// archived chat, and the upload the transcript shows.
async fn seed_forge(root: &Path) {
    let forge = assemble(EngineProfile::development(root, "local", "local"));
    let device = forge.device_id.clone();
    forge
        .workspace
        .create_space(
            "space-1",
            &device,
            "/tmp/proj",
            Some("Project".into()),
            false,
        )
        .expect("create space");
    forge
        .workspace
        .create_chat("chat-1", Some("space-1"), None, None, None)
        .expect("create chat");
    forge
        .workspace
        .rename_chat("chat-1", "Fix the flaky test")
        .expect("title");
    forge
        .workspace
        .create_chat("chat-old", Some("space-1"), None, None, None)
        .expect("create archived chat");
    forge
        .workspace
        .set_chat_archived("chat-old", true)
        .expect("archive");
    forge.shutdown().await;

    let uploads = root.join("uploads");
    std::fs::create_dir_all(&uploads).expect("uploads dir");
    std::fs::write(uploads.join("shown-ab-shot.png"), b"png").expect("upload");
    let store = zeron_sync::DocsStore::open(root.join("orgs").join("local").join("local"))
        .expect("open forge store");
    store
        .save_snapshot("chat-1", &forge_transcript(&device, &uploads))
        .expect("save transcript");
}

#[tokio::test]
async fn a_forge_workspace_imports_once_in_this_schema() {
    let dir = tempfile::tempdir().expect("tempdir");
    let forge_root = dir.path().join("forge");
    seed_forge(&forge_root).await;
    let target_dir = dir.path().join("zeron");
    let target = assemble(EngineProfile::local(&target_dir).expect("local profile"));
    let request = ForgeImportRequest {
        source: Some(forge_root.clone()),
        ..Default::default()
    };
    let import = |dry_run| {
        run(
            &target.workspace,
            &target.doc_host,
            &target.uploads,
            &request,
            dry_run,
        )
        .expect("import")
    };

    let preview = import(true);
    assert_eq!((preview.spaces_imported, preview.chats_imported), (1, 2));
    assert_eq!(preview.uploads_copied, 1);
    assert!(
        target.workspace.chat("chat-1").expect("read").is_none(),
        "a preview writes nothing"
    );

    let summary = import(false);
    assert!(summary.errors.is_empty(), "{:?}", summary.errors);
    assert_eq!((summary.spaces_imported, summary.chats_imported), (1, 2));
    assert_eq!(summary.messages, 2);
    assert_eq!(summary.dropped_parts.get("tag"), Some(&1));

    let row = target
        .workspace
        .chat("chat-1")
        .expect("read")
        .expect("imported row");
    assert_eq!(row.title.as_deref(), Some("Fix the flaky test"));
    assert_eq!(row.space_id.as_deref(), Some("space-1"));
    assert_eq!(row.room_gen, Some(2), "imported chats are chat2-born");
    let archived = target.workspace.chat("chat-old").expect("read");
    assert!(archived.is_some_and(|chat| chat.archived));
    assert!(target.workspace.space("space-1").expect("read").is_some());

    let store = zeron_sync::DocsStore::open(target_dir.join("profiles").join("local"))
        .expect("open target store");
    let (bytes, cursor, epoch) = store
        .load_snapshot_with_cursor("chat-1")
        .expect("load")
        .expect("imported doc");
    assert_eq!((cursor, epoch), (0, 2));
    let doc = LoroDoc::new();
    doc.import(&bytes).expect("import doc");
    let entries = SessionDoc::from_doc(doc).read_entries().expect("entries");
    let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["u1", "a1"], "message ids are kept");
    assert_eq!(entries[0].role, MessageRole::User);
    assert!(matches!(
        &entries[0].parts[..],
        [MessagePart::Text { text, .. }] if text == "look at [a.rs](zeron-file:/tmp/proj/a.rs)"
    ));

    let copied = target.uploads.dir().join("forge").join("shown-ab-shot.png");
    assert!(copied.is_file(), "the upload is copied");
    let [
        MessagePart::Reasoning { text: thinking, .. },
        MessagePart::Tool { call, .. },
        MessagePart::Image { path, name, .. },
        MessagePart::Text { text: caption, .. },
    ] = &entries[1].parts[..]
    else {
        panic!("reply parts: {:?}", entries[1].parts);
    };
    assert_eq!(thinking, "the test races the watcher");
    assert!(call.is_subagent_spawn());
    assert!(matches!(call, ToolCall::Unknown { name, .. } if name == "Agent: Scout the repo"));
    assert_eq!(Path::new(path), copied);
    assert_eq!(name, "shown-ab-shot.png");
    assert_eq!(caption, "The flaky run");

    let again = import(false);
    assert_eq!((again.spaces_imported, again.chats_imported), (0, 0));
    assert_eq!((again.spaces_skipped, again.chats_skipped), (1, 2));
    assert_eq!(again.uploads_copied, 0);
}

#[tokio::test]
async fn hosted_by_brings_only_that_hosts_chats() {
    let dir = tempfile::tempdir().expect("tempdir");
    let forge_root = dir.path().join("forge");
    seed_forge(&forge_root).await;
    let forge_device = std::fs::read_to_string(forge_root.join("device-id"))
        .expect("forge device id")
        .trim()
        .to_string();
    let target_dir = dir.path().join("zeron");
    let target = assemble(EngineProfile::local(&target_dir).expect("local profile"));
    let import = |hosts: &[&str]| {
        let request = ForgeImportRequest {
            source: Some(forge_root.clone()),
            hosted_by: hosts.iter().map(|h| h.to_string()).collect(),
            ..Default::default()
        };
        run(
            &target.workspace,
            &target.doc_host,
            &target.uploads,
            &request,
            false,
        )
        .expect("import")
    };

    let elsewhere = import(&["another-device"]);
    assert_eq!(
        (elsewhere.spaces_imported, elsewhere.chats_imported),
        (1, 0)
    );
    assert!(target.workspace.chat("chat-1").expect("read").is_none());

    let own = import(&[&forge_device]);
    assert_eq!((own.spaces_skipped, own.chats_imported), (1, 2));
    assert!(target.workspace.chat("chat-1").expect("read").is_some());
}
