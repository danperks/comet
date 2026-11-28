//! Write parsed chats into the workspace: docs first (offline snapshots), the
//! registry row last, so a chat is never clickable before its transcript
//! exists.
//!
//! Docs are saved at room cursor 0 on the chat2 epoch, like `local_import`:
//! the first room join pushes the whole log, and `DocHost::open_local` never
//! routes an imported chat down the legacy adopt path.
//!
//! Clear only deletes rows. The local snapshot (and the chat's room lineage)
//! stays, and a re-import of the same id restores just the row — minting a
//! fresh doc under an id whose room already has history would merge the two
//! and double every message.

use chrono::{DateTime, Utc};
use zeron_doc::{MessagePart, MessageRole, MessageStatus, SessionDoc, SessionMessageEntry};
use zeron_proto::{Chat, ChatConfig, SandboxLevel, Session};

use super::{
    ClearImportedResult, IMPORT_SOURCE_KEY, ImportError, ImportResult, ImportSource, ParsedChat,
    ParsedMessage, ScannedChat, imported_chat_id, load_chat_for, loader_is_subagent, map, space,
    subagents,
};
use crate::EngineError;
use crate::chat2_host::CHAT2_DOC_EPOCH;
use crate::doc_host::DocHost;
use crate::uploads::Uploads;
use crate::workspace_host::WorkspaceHost;

/// Import one already-scanned source into the workspace as chats.
pub fn apply_import(
    workspace: &WorkspaceHost,
    docs: &DocHost,
    uploads: &Uploads,
    source: ImportSource,
    chats: &[ScannedChat],
    cutoff_ms: Option<i64>,
) -> ImportResult {
    let mut result = ImportResult::default();
    let device_id = docs.device_id().to_string();
    let fail = |result: &mut ImportResult, scan: &ScannedChat, message: String| {
        result.failed += 1;
        result.errors.push(ImportError {
            foreign_id: scan.foreign_id.clone(),
            message,
        });
    };
    for scan in chats {
        if loader_is_subagent(&scan.loader) || !scan.within_cutoff(cutoff_ms) {
            result.skipped += 1;
            continue;
        }
        let chat_id = imported_chat_id(&device_id, source, &scan.foreign_id);
        match workspace.chat(&chat_id) {
            Ok(Some(_)) => {
                result.skipped += 1;
                continue;
            }
            Ok(None) => {}
            Err(err) => {
                fail(&mut result, scan, err.to_string());
                continue;
            }
        }
        let restore_only = match docs.store().has_snapshot(&chat_id) {
            Ok(has) => has,
            Err(err) => {
                fail(&mut result, scan, err.to_string());
                continue;
            }
        };
        let parsed = match load_chat_for(source, scan) {
            Ok(parsed) if parsed.messages.is_empty() => {
                result.skipped += 1;
                continue;
            }
            Ok(parsed) => parsed,
            Err(err) => {
                fail(&mut result, scan, err);
                continue;
            }
        };
        let written = write_chat(
            workspace,
            docs,
            uploads,
            source,
            &chat_id,
            &device_id,
            &parsed,
            scan.loader.parent_transcript(),
            restore_only,
        );
        match written {
            Ok(()) => result.imported += 1,
            Err(err) => fail(&mut result, scan, err.to_string()),
        }
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn write_chat(
    workspace: &WorkspaceHost,
    docs: &DocHost,
    uploads: &Uploads,
    source: ImportSource,
    chat_id: &str,
    device_id: &str,
    parsed: &ParsedChat,
    parent_path: Option<&std::path::Path>,
    restore_only: bool,
) -> Result<(), EngineError> {
    if !restore_only {
        let mut entries = entries_for(&parsed.messages, device_id, parsed.activity_ms, |parts| {
            map::materialize_import_attachments(parts, uploads, source.as_str())
        });
        subagents::attach(
            docs,
            chat_id,
            device_id,
            source,
            parent_path,
            &parsed.messages,
            &mut entries,
            parsed.activity_ms,
        )
        .map_err(EngineError::Other)?;
        save_doc(docs, chat_id, &entries)?;
    }

    let mut model_options = serde_json::Map::new();
    model_options.insert(
        IMPORT_SOURCE_KEY.to_string(),
        serde_json::Value::String(source.as_str().to_string()),
    );
    let config = ChatConfig {
        harness: source.harness(),
        model: None,
        reasoning: None,
        model_options,
        sandbox: SandboxLevel::WorkspaceWrite,
        access: Default::default(),
        plan: false,
    };
    let space_id = space::match_or_create_space(workspace, device_id, parsed.cwd.as_deref())?;
    workspace.create_chat(
        chat_id,
        space_id.as_deref(),
        space_id.is_none().then_some(device_id),
        Some(config),
        parsed.cwd.clone(),
    )?;
    let Some(mut chat) = workspace.chat(chat_id)? else {
        return Err(EngineError::Other(format!(
            "imported chat {chat_id} vanished"
        )));
    };
    stamp_row(&mut chat, parsed);
    chat.branch = super::branch::for_import(parsed.branch.as_deref(), parsed.cwd.as_deref());
    let applied = parsed.state.resolve(
        parsed.activity_ms,
        // Transcript state is only as fresh as the transcript itself.
        parsed.activity_ms,
        Utc::now().timestamp_millis(),
    );
    chat.archived = applied.archived;
    // The synced seen marker: stamped at the chat's own last activity so a
    // historical import reads as seen, not as a wall of attention dots.
    chat.last_seen_at = applied
        .seen_at_ms
        .and_then(DateTime::<Utc>::from_timestamp_millis);
    workspace.import_chat_row(&chat)?;
    if let Some(status) = applied.session {
        workspace.record_session(&Session {
            last_completed_turn: None,
            last_turn_outcome: None,
            terminal_activity: None,
            running_subagents: 0,
            background_tasks: Vec::new(),
            waiting: None,
            blocked_on_wait: false,
            chat_id: chat_id.to_string(),
            device_id: device_id.to_string(),
            status,
            started_at: None,
            updated_at: Utc::now(),
        });
    }
    Ok(())
}

/// Title and timestamps. Imported rows sort like native ones: off the user's
/// last turn, not the agent's closing message.
fn stamp_row(chat: &mut Chat, parsed: &ParsedChat) {
    chat.title = parsed
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .or_else(|| inferred_title(&parsed.messages));
    let last_user_ms = parsed
        .messages
        .iter()
        .filter(|m| m.role == MessageRole::User)
        .filter_map(|m| m.created_ms)
        .max();
    chat.last_message_at =
        DateTime::<Utc>::from_timestamp_millis(last_user_ms.unwrap_or(parsed.activity_ms));
    if let Some(created) = parsed
        .created_ms
        .or_else(|| parsed.messages.iter().filter_map(|m| m.created_ms).min())
        .and_then(DateTime::<Utc>::from_timestamp_millis)
    {
        chat.created_at = created;
    }
}

/// Parsed messages as complete doc entries. `map_parts` rewrites non-empty
/// part lists (attachment materialization on the parent).
pub(super) fn entries_for(
    messages: &[ParsedMessage],
    device_id: &str,
    fallback_ms: i64,
    map_parts: impl Fn(&[MessagePart]) -> Vec<MessagePart>,
) -> Vec<SessionMessageEntry> {
    messages
        .iter()
        .enumerate()
        .map(|(ix, msg)| SessionMessageEntry {
            id: msg.id.clone(),
            role: msg.role,
            parts: if msg.parts.is_empty() {
                vec![map::text_part(format!("t{ix}"), msg.text.clone())]
            } else {
                map_parts(&msg.parts)
            },
            created_at: msg.created_ms.unwrap_or(fallback_ms),
            device_id: device_id.to_string(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            duration_ms: None,
        })
        .collect()
}

/// Build `doc_id` offline and save it as a chat2 snapshot at cursor 0.
pub(super) fn save_doc(
    docs: &DocHost,
    doc_id: &str,
    entries: &[SessionMessageEntry],
) -> Result<(), EngineError> {
    let doc_err = |e: zeron_doc::DocError| EngineError::Other(e.to_string());
    let doc = SessionDoc::init(doc_id).map_err(doc_err)?;
    for entry in entries {
        doc.push_message(entry).map_err(doc_err)?;
    }
    let bytes = doc.export_snapshot().map_err(doc_err)?;
    docs.store()
        .save_snapshot_with_cursor(doc_id, &bytes, 0, CHAT2_DOC_EPOCH)?;
    Ok(())
}

/// Delete the rows this importer created for `source`. Snapshots stay (see
/// the module docs), so a later import restores the same chats.
pub fn clear_imported(
    workspace: &WorkspaceHost,
    source: ImportSource,
) -> Result<ClearImportedResult, EngineError> {
    let mut cleared = 0;
    for chat in workspace.read_chats()? {
        if chat_import_source(&chat) == Some(source) && workspace.delete_chat(&chat.id)? {
            cleared += 1;
        }
    }
    Ok(ClearImportedResult { cleared })
}

fn chat_import_source(chat: &Chat) -> Option<ImportSource> {
    let raw = chat
        .config
        .as_ref()?
        .model_options
        .get(IMPORT_SOURCE_KEY)?
        .as_str()?;
    ImportSource::ALL.into_iter().find(|s| s.as_str() == raw)
}

fn inferred_title(messages: &[ParsedMessage]) -> Option<String> {
    messages
        .iter()
        .find(|m| m.role == MessageRole::User)
        .map(|m| {
            let line = m
                .text
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or(&m.text);
            let mut t = line.trim().to_string();
            if t.chars().count() > 72 {
                t = t.chars().take(72).collect();
                t.push('…');
            }
            t
        })
        .filter(|t| !t.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript_import::ChatLoader;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reimport_after_clear_restores_the_row_and_keeps_the_snapshot() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let core = crate::EngineCore::assemble(
            tmp.path(),
            std::sync::Arc::new(crate::HarnessRegistry::new()),
            zeron_proto::HarnessId::Mock,
            None,
        )
        .expect("assemble");
        let scan = ScannedChat {
            foreign_id: "restore-me".into(),
            title: Some("Restore".into()),
            cwd: None,
            created_ms: Some(1),
            activity_ms: 2,
            loader: ChatLoader::Jsonl {
                path: std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/import/ide-transcript.jsonl"),
            },
            state: Default::default(),
        };
        let run = || {
            apply_import(
                &core.workspace,
                &core.doc_host,
                &core.uploads,
                ImportSource::CursorIde,
                std::slice::from_ref(&scan),
                None,
            )
        };
        assert_eq!(run().imported, 1);
        let id = imported_chat_id(
            core.doc_host.device_id(),
            ImportSource::CursorIde,
            "restore-me",
        );
        let store = core.doc_host.store();
        let (bytes, cursor, epoch) = store
            .load_snapshot_with_cursor(&id)
            .unwrap()
            .expect("snapshot saved");
        assert_eq!((cursor, epoch), (0, CHAT2_DOC_EPOCH));

        clear_imported(&core.workspace, ImportSource::CursorIde).expect("clear");
        assert!(core.workspace.chat(&id).unwrap().is_none());
        assert!(store.has_snapshot(&id).unwrap(), "clear keeps the snapshot");

        assert_eq!(run().imported, 1);
        assert!(core.workspace.chat(&id).unwrap().is_some());
        assert_eq!(
            store.load_snapshot(&id).unwrap().expect("snapshot"),
            bytes,
            "restore never rewrites the doc"
        );
    }
}
