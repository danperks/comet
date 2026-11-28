//! Transcript import: parsers, cutoff filter, secret filtering, the writer
//! (dedup, clear, restore) and imported subagent threads.

use std::path::Path;
use std::sync::Arc;

use zeron_doc::{MessagePart, MessageRole, SessionMessageEntry, SubagentStatus};
use zeron_engine::transcript_import::{
    ChatLoader, IMPORT_SOURCE_KEY, ImportRange, ImportResult, ImportSource, ScannedChat,
    apply_import, clear_imported, imported_chat_id, load_chat, load_chat_for, resolve_cutoff,
};
use zeron_engine::{EngineCore, HarnessRegistry};
use zeron_proto::HarnessId;

fn assemble(dir: &Path) -> EngineCore {
    std::fs::create_dir_all(dir).expect("data dir");
    EngineCore::assemble(dir, Arc::new(HarnessRegistry::new()), HarnessId::Mock, None)
        .expect("engine assembles")
}

fn import(core: &EngineCore, source: ImportSource, scans: &[ScannedChat]) -> ImportResult {
    apply_import(
        &core.workspace,
        &core.doc_host,
        &core.uploads,
        source,
        scans,
        None,
    )
}

fn chat_id(core: &EngineCore, source: ImportSource, foreign_id: &str) -> String {
    imported_chat_id(core.doc_host.device_id(), source, foreign_id)
}

fn entries(core: &EngineCore, doc_id: &str) -> Vec<SessionMessageEntry> {
    core.doc_host
        .open(doc_id)
        .expect("open doc")
        .doc()
        .read_entries()
        .expect("read entries")
}

/// `(part id, subagent_ref, subagent_status)` of every spawn chip.
fn spawn_chips(
    entries: &[SessionMessageEntry],
) -> Vec<(String, Option<String>, Option<SubagentStatus>)> {
    entries
        .iter()
        .flat_map(|e| e.parts.iter())
        .filter_map(|p| match p {
            MessagePart::Tool {
                id,
                call,
                subagent_ref,
                subagent_status,
                ..
            } if call.is_subagent_spawn() => {
                Some((id.clone(), subagent_ref.clone(), *subagent_status))
            }
            _ => None,
        })
        .collect()
}

fn fixture(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/import")
        .join(name)
}

fn jsonl_scan(foreign_id: &str, title: Option<&str>, path: std::path::PathBuf) -> ScannedChat {
    ScannedChat {
        foreign_id: foreign_id.into(),
        title: title.map(str::to_string),
        cwd: None,
        created_ms: Some(1_786_000_000_000),
        activity_ms: 1_786_348_800_000,
        state: Default::default(),
        loader: ChatLoader::Jsonl { path },
    }
}

fn texts(parts: &[MessagePart]) -> String {
    parts
        .iter()
        .filter_map(|p| match p {
            MessagePart::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn jsonl_fixture_round_trips_title_and_text() {
    let scan = jsonl_scan(
        "fixture/ide",
        Some("Sidebar rename"),
        fixture("ide-transcript.jsonl"),
    );
    let parsed = load_chat(&scan).expect("parse fixture");
    assert_eq!(parsed.messages.len(), 2);
    assert!(parsed.messages[0].text.contains("sidebar"));
    assert!(parsed.messages[1].text.contains("Import section"));
}

#[test]
fn cursor_thinking_is_not_merged_into_assistant_text() {
    let scan = jsonl_scan(
        "fixture/cursor-think",
        Some("Refunds"),
        fixture("cursor-thinking.jsonl"),
    );
    let parsed = load_chat_for(ImportSource::CursorIde, &scan).expect("parse thinking");
    assert_eq!(parsed.messages.len(), 2);
    let assistant = &parsed.messages[1];
    let thinks: Vec<&str> = assistant
        .parts
        .iter()
        .filter_map(|p| match p {
            MessagePart::Reasoning { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        thinks,
        [
            "Look at the refund handler first.",
            "Keep the public copy short."
        ]
    );
    let assistant_text = texts(&assistant.parts);
    assert!(assistant_text.contains("Refunds run through processRefund."));
    assert!(assistant_text.contains("That's the whole path."));
    assert!(!assistant_text.contains("Look at the refund handler"));
    assert!(!assistant_text.contains("Keep the public copy short"));
    assert!(!assistant_text.contains("<thinking>"));
    assert!(
        assistant
            .parts
            .iter()
            .any(|p| matches!(p, MessagePart::Tool { .. }))
    );
}

#[test]
fn cursor_app_jsonl_is_one_to_one_with_tools_and_drops_timestamps() {
    let mut scan = jsonl_scan(
        "fixture/cursor-app",
        Some("Sidebar rename"),
        fixture("cursor-app-transcript.jsonl"),
    );
    scan.cwd = Some("/Users/example/Coding/zeron".into());
    let parsed = load_chat_for(ImportSource::CursorIde, &scan).expect("parse cursor app");
    assert_eq!(parsed.messages.len(), 4, "two turns, assistants merged");
    assert_eq!(parsed.messages[0].role, MessageRole::User);
    assert_eq!(parsed.messages[0].text, "Rename the sidebar Import entry");
    assert_eq!(
        parsed.messages[0].parts.len(),
        1,
        "timestamp and user_info wrappers drop: {:?}",
        parsed.messages[0].parts
    );
    let user_text = texts(&parsed.messages[0].parts);
    assert!(!user_text.contains("<timestamp>") && !user_text.contains("5:13 PM"));
    assert!(!user_text.contains("<user_query>") && !user_text.contains("darwin"));
    assert_eq!(parsed.messages[1].role, MessageRole::Assistant);
    assert!(
        parsed.messages[1]
            .parts
            .iter()
            .any(|p| matches!(p, MessagePart::Tool { .. })),
        "tool_use mapped: {:?}",
        parsed.messages[1].parts
    );
    let assistant_text = texts(&parsed.messages[1].parts);
    assert!(assistant_text.contains("I'll look at the sidebar."));
    assert!(assistant_text.contains("Renamed the Import section."));
    assert_eq!(parsed.messages[2].text, "Ship it");
    assert_eq!(parsed.messages[3].text, "Shipped.");
}

#[test]
fn cutoff_excludes_older_transcripts() {
    let now = 1_786_348_800_000;
    let cutoff = resolve_cutoff(ImportRange::Days7, None, now).unwrap();
    let mut recent = jsonl_scan("recent", None, fixture("ide-transcript.jsonl"));
    recent.activity_ms = now - 86_400_000;
    let mut old = jsonl_scan("old", None, fixture("ide-transcript.jsonl"));
    old.activity_ms = now - 14 * 86_400_000;
    assert!(recent.within_cutoff(Some(cutoff)));
    assert!(!old.within_cutoff(Some(cutoff)));
}

#[test]
fn cli_blobs_skip_system_keep_text() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let session = tmp.path().join("sess");
    std::fs::create_dir_all(&session).unwrap();
    std::fs::write(
        session.join("meta.json"),
        r#"{"schemaVersion":1,"createdAtMs":1786000000000,"hasConversation":true,"title":"CLI fixture","updatedAtMs":1786348800000,"cwd":"/tmp"}"#,
    )
    .unwrap();
    let db = session.join("store.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE blobs (id TEXT PRIMARY KEY, data BLOB);
         CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);",
    )
    .unwrap();
    for (id, json) in [
        ("s", r#"{"role":"system","content":"You are Auto"}"#),
        (
            "u",
            r#"{"role":"user","content":[{"type":"text","text":"<user_info>os</user_info>\nShip the importer"}]}"#,
        ),
        (
            "a",
            r#"{"role":"assistant","content":[{"type":"reasoning"},{"type":"text","text":"Shipped."}]}"#,
        ),
    ] {
        conn.execute(
            "INSERT INTO blobs VALUES (?1, ?2)",
            rusqlite::params![id, json.as_bytes()],
        )
        .unwrap();
    }
    let scan = ScannedChat {
        foreign_id: "cli-1".into(),
        title: Some("CLI fixture".into()),
        cwd: Some("/tmp".into()),
        created_ms: Some(1_786_000_000_000),
        activity_ms: 1_786_348_800_000,
        state: Default::default(),
        loader: ChatLoader::Cli {
            session_dir: session,
        },
    };
    let parsed = load_chat(&scan).expect("cli parse");
    assert_eq!(parsed.messages.len(), 2);
    assert_eq!(parsed.messages[0].text, "Ship the importer");
    assert_eq!(parsed.messages[1].text, "Shipped.");
}

#[test]
fn secret_env_dump_is_dropped() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let path = tmp.path().join("secrets.jsonl");
    let dump = "API_KEY=sk-aaaaaaaa\nDATABASE_URL=postgres://x\nAWS_SECRET_ACCESS_KEY=wJalr\nREDIS_URL=redis://localhost\nOPENAI_API_KEY=sk-bbbb\nSTRIPE_SECRET=sk_live_xxx\nGITHUB_TOKEN=ghp_xxx\nANTHROPIC_API_KEY=sk-ant-xxx\n";
    std::fs::write(
        &path,
        format!(
            "{}\n{}",
            serde_json::json!({"role":"user","message":{"content":[{"type":"text","text": dump}]}}),
            serde_json::json!({"role":"assistant","message":{"content":[{"type":"text","text":"ok"}]}})
        ),
    )
    .unwrap();
    let mut scan = jsonl_scan("secrets", None, path);
    scan.created_ms = None;
    scan.activity_ms = 1;
    let parsed = load_chat(&scan).unwrap();
    assert_eq!(parsed.messages.len(), 1);
    assert_eq!(parsed.messages[0].text, "ok");
}

#[test]
fn parent_transcript_keeps_task_chip_drops_subagent_digest() {
    let scan = jsonl_scan(
        "fixture/parent",
        Some("Hide archive"),
        fixture("parent-with-subagent.jsonl"),
    );
    let parsed = load_chat_for(ImportSource::CursorIde, &scan).expect("parse parent");
    assert_eq!(parsed.messages.len(), 4, "{:?}", parsed.messages);
    assert_eq!(parsed.messages[0].text, "Hide the archive button");
    assert!(
        parsed.messages[1].parts.iter().any(|p| matches!(
            p,
            MessagePart::Tool { call, .. } if call.is_subagent_spawn()
        )),
        "Task stays an Agent spawn chip: {:?}",
        parsed.messages[1].parts
    );
    assert!(!parsed.messages.iter().any(|m| {
        m.text
            .contains("follow-up actions in response to the subagent")
            || m.text.contains("Add QR pairing login")
    }));
    assert_eq!(parsed.messages[2].text, "Ship it");
    assert_eq!(parsed.messages[3].text, "Shipped.");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn apply_import_dedups_on_rerun() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let scan = jsonl_scan(
        "dedup-chat",
        Some("Imported fixture"),
        fixture("ide-transcript.jsonl"),
    );
    let first = import(&core, ImportSource::CursorIde, &[scan.clone()]);
    assert_eq!(first.imported, 1, "{first:?}");
    assert_eq!(first.failed, 0, "{:?}", first.errors);
    let id = chat_id(&core, ImportSource::CursorIde, "dedup-chat");
    let row = core.workspace.chat(&id).unwrap().expect("chat exists");
    assert_eq!(row.title.as_deref(), Some("Imported fixture"));
    assert_eq!(
        row.last_message_at,
        chrono::DateTime::from_timestamp_millis(1_786_348_800_000)
    );
    assert_eq!(
        row.created_at,
        chrono::DateTime::from_timestamp_millis(1_786_000_000_000).unwrap()
    );
    assert_eq!(row.room_gen, Some(2), "born chat2");
    let config = row.config.unwrap();
    assert_eq!(config.harness, HarnessId::Cursor);
    assert_eq!(
        config
            .model_options
            .get(IMPORT_SOURCE_KEY)
            .and_then(|v| v.as_str()),
        Some("cursor-ide")
    );
    assert_eq!(entries(&core, &id).len(), 2);

    let second = import(&core, ImportSource::CursorIde, &[scan]);
    assert_eq!(second.imported, 0);
    assert_eq!(second.skipped, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_import_uses_claude_harness() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let mut scan = jsonl_scan(
        "claude-1",
        Some("Claude fixture"),
        fixture("claude-session.jsonl"),
    );
    scan.created_ms = None;
    let result = import(&core, ImportSource::ClaudeCode, &[scan]);
    assert_eq!(result.imported, 1, "{result:?}");
    let id = chat_id(&core, ImportSource::ClaudeCode, "claude-1");
    let row = core.workspace.chat(&id).unwrap().expect("chat exists");
    assert_eq!(row.config.unwrap().harness, HarnessId::ClaudeCode);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clear_imported_removes_tagged_chats_and_reimport_restores_without_duplicates() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let scan = jsonl_scan(
        "clear-me",
        Some("Will clear"),
        fixture("ide-transcript.jsonl"),
    );
    let first = import(&core, ImportSource::CursorIde, &[scan.clone()]);
    assert_eq!(first.imported, 1, "{first:?}");
    let id = chat_id(&core, ImportSource::CursorIde, "clear-me");
    assert!(core.workspace.chat(&id).unwrap().is_some());
    let before = entries(&core, &id);

    // Another source's chats are untouched.
    let cleared = clear_imported(&core.workspace, ImportSource::ClaudeCode).expect("clear");
    assert_eq!(cleared.cleared, 0);
    let cleared = clear_imported(&core.workspace, ImportSource::CursorIde).expect("clear");
    assert_eq!(cleared.cleared, 1);
    assert!(core.workspace.chat(&id).unwrap().is_none());

    let second = import(&core, ImportSource::CursorIde, &[scan]);
    assert_eq!(second.imported, 1, "{second:?}");
    let row = core.workspace.chat(&id).unwrap().expect("row restored");
    assert_eq!(row.title.as_deref(), Some("Will clear"));
    let after = entries(&core, &id);
    assert_eq!(
        after.iter().map(|e| &e.id).collect::<Vec<_>>(),
        before.iter().map(|e| &e.id).collect::<Vec<_>>(),
        "restore keeps the original doc, never a second copy"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn apply_import_keeps_parent_skips_nested_subagent() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let parent = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    let child = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
    let parent_dir = tmp
        .path()
        .join("zeron")
        .join("agent-transcripts")
        .join(parent);
    std::fs::create_dir_all(parent_dir.join("subagents")).unwrap();
    let parent_jsonl = parent_dir.join(format!("{parent}.jsonl"));
    let child_jsonl = parent_dir.join("subagents").join(format!("{child}.jsonl"));
    std::fs::copy(fixture("parent-with-subagent.jsonl"), &parent_jsonl).unwrap();
    std::fs::copy(fixture("subagent-thread.jsonl"), &child_jsonl).unwrap();

    let core = assemble(&tmp.path().join("data"));
    let parent_scan = jsonl_scan(
        &format!("zeron/{parent}"),
        Some("Hide archive"),
        parent_jsonl,
    );
    let nested_scan = jsonl_scan(
        &format!("zeron/{child}"),
        Some("Add QR pairing"),
        child_jsonl,
    );
    let result = import(&core, ImportSource::CursorIde, &[parent_scan, nested_scan]);
    assert_eq!(result.imported, 1, "{result:?}");
    assert!(result.skipped >= 1, "{result:?}");
    assert_eq!(result.failed, 0, "{:?}", result.errors);
    let parent_id = chat_id(&core, ImportSource::CursorIde, &format!("zeron/{parent}"));
    let child_id = chat_id(&core, ImportSource::CursorIde, &format!("zeron/{child}"));
    assert!(core.workspace.chat(&parent_id).unwrap().is_some());
    assert!(core.workspace.chat(&child_id).unwrap().is_none());
    assert_eq!(core.workspace.read_chats().unwrap().len(), 1);

    let chips = spawn_chips(&entries(&core, &parent_id));
    assert_eq!(chips.len(), 1, "{chips:?}");
    let (_, sub_ref, status) = &chips[0];
    assert_eq!(*status, Some(SubagentStatus::Done));
    let sub_ref = sub_ref.as_deref().expect("chip indexes its subagent doc");
    let child_entries = entries(&core, sub_ref);
    assert_eq!(child_entries.len(), 2, "{child_entries:?}");
    assert!(
        child_entries[0].parts.iter().any(|p| matches!(
            p,
            MessagePart::Text { text, .. } if text.contains("QR pairing login")
        )),
        "{:?}",
        child_entries[0].parts
    );
    assert_eq!(
        core.workspace.read_chats().unwrap().len(),
        1,
        "no row for the child"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parent_with_two_child_tasks_links_both_without_sibling_chats() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let parent = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
    let child_a = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
    let child_b = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee";
    let parent_dir = tmp
        .path()
        .join("zeron")
        .join("agent-transcripts")
        .join(parent);
    std::fs::create_dir_all(parent_dir.join("subagents")).unwrap();
    let parent_jsonl = parent_dir.join(format!("{parent}.jsonl"));
    // Hide archive is spawned first, but its thread sorts second on disk:
    // pairing must go by title, not position.
    std::fs::write(
        &parent_jsonl,
        r#"{"role":"user","message":{"content":[{"type":"text","text":"Do both"}]}}
{"role":"assistant","message":{"content":[{"type":"text","text":"Starting helpers."},{"type":"tool_use","id":"task-b","name":"Task","input":{"description":"Hide archive","prompt":"hide"}},{"type":"tool_use","id":"task-a","name":"Task","input":{"description":"Pairing QR","prompt":"pair"}}]}}
{"role":"turn_ended"}
"#,
    )
    .unwrap();
    std::fs::copy(
        fixture("subagent-thread.jsonl"),
        parent_dir
            .join("subagents")
            .join(format!("{child_a}.jsonl")),
    )
    .unwrap();
    std::fs::write(
        parent_dir.join("subagents").join(format!("{child_b}.jsonl")),
        r#"{"role":"user","message":{"content":[{"type":"text","text":"<user_query>Hide the archive button on iOS</user_query>"}]}}
{"role":"assistant","message":{"content":[{"type":"text","text":"Hidden."}]}}
"#,
    )
    .unwrap();

    let core = assemble(&tmp.path().join("data"));
    let scan = jsonl_scan(&format!("zeron/{parent}"), Some("Do both"), parent_jsonl);
    let result = import(&core, ImportSource::CursorIde, &[scan]);
    assert_eq!(result.imported, 1, "{result:?}");
    let parent_id = chat_id(&core, ImportSource::CursorIde, &format!("zeron/{parent}"));
    let chats = core.workspace.read_chats().unwrap();
    assert_eq!(
        chats.len(),
        1,
        "subagent jsonl must stay off Home: {chats:?}"
    );

    let chips = spawn_chips(&entries(&core, &parent_id));
    assert_eq!(chips.len(), 2, "{chips:?}");
    let first_user = |doc_id: &str| {
        entries(&core, doc_id)
            .into_iter()
            .find(|e| e.role == MessageRole::User)
            .map(|e| texts(&e.parts))
            .unwrap_or_default()
    };
    for (part_id, sub_ref, status) in &chips {
        assert_eq!(*status, Some(SubagentStatus::Done), "{part_id}");
        let sub_ref = sub_ref.as_deref().expect("both chips linked");
        let want = if part_id == "task-b" {
            "archive"
        } else {
            "QR pairing"
        };
        assert!(first_user(sub_ref).contains(want), "{part_id} → {sub_ref}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cursor_image_files_import_as_durable_attachment_refs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let source_image = tmp.path().join("cursor asset.png");
    std::fs::write(&source_image, b"\x89PNG\r\n\x1a\ncursor-owned-image-bytes").unwrap();
    let missing = tmp.path().join("gone.png");
    let transcript = tmp.path().join("image.jsonl");
    let user = format!(
        "<timestamp>Tuesday, Aug 11, 2026, 8:00 AM (UTC+1)</timestamp>\n<image_files>\n1. {}\n2. {}\n</image_files>\n<user_query>Describe this</user_query>",
        source_image.display(),
        missing.display()
    );
    std::fs::write(
        &transcript,
        format!(
            "{}\n{}",
            serde_json::json!({"role":"user","message":{"content":[{"type":"text","text":user}]}}),
            serde_json::json!({"role":"assistant","message":{"content":[{"type":"thinking","thinking":"Inspect the image."},{"type":"text","text":"Done."}]}})
        ),
    )
    .unwrap();
    let core = assemble(&tmp.path().join("data"));
    let scan = jsonl_scan("cursor-image", Some("Image"), transcript);
    let result = import(&core, ImportSource::CursorIde, &[scan]);
    assert_eq!(result.imported, 1, "{result:?}");
    let entries = entries(
        &core,
        &chat_id(&core, ImportSource::CursorIde, "cursor-image"),
    );
    let user_text = texts(&entries[0].parts);
    let durable = user_text
        .lines()
        .find_map(|line| line.strip_prefix("- "))
        .expect("attachment ref");
    assert!(Path::new(durable).is_file(), "{durable}");
    assert!(Path::new(durable).starts_with(core.uploads.dir().canonicalize().unwrap()));
    assert_ne!(durable, source_image.to_string_lossy());
    assert!(user_text.contains("Describe this"));
    assert!(
        user_text.contains("Attached image unavailable"),
        "the missing file degrades to one line: {user_text}"
    );
    assert!(!user_text.contains("8:00 AM"), "timestamps drop");
    assert!(
        entries[1]
            .parts
            .iter()
            .any(|part| matches!(part, MessagePart::Reasoning { .. }))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cursor_thinking_persists_as_reasoning_part() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let core = assemble(&tmp.path().join("data"));
    let scan = jsonl_scan(
        "cursor-think-persist",
        Some("Think"),
        fixture("cursor-thinking.jsonl"),
    );
    let result = import(&core, ImportSource::CursorIde, &[scan]);
    assert_eq!(result.imported, 1, "{result:?}");
    let entries = entries(
        &core,
        &chat_id(&core, ImportSource::CursorIde, "cursor-think-persist"),
    );
    assert_eq!(entries.len(), 2);
    assert!(
        entries[1].parts.iter().any(|p| matches!(
            p,
            MessagePart::Reasoning { text, .. } if text == "Look at the refund handler first."
        )),
        "{:?}",
        entries[1].parts
    );
    assert!(!entries[1].parts.iter().any(|p| matches!(
        p,
        MessagePart::Text { text, .. } if text.contains("Look at the refund")
    )));
}
