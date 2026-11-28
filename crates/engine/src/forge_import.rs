//! Forge → Zeron workspace import (`ImportForgeWorkspace`).
//!
//! Forge is the Comet-lineage fork this build replaces. Its data dir
//! (`~/.comet-native`) keeps the store shape of an account profile here —
//! `orgs/<org>/<user>/docs.sqlite3`, one registry doc plus one Loro doc per
//! chat — so space and chat rows copy across verbatim. Transcripts do not:
//! Forge writes part kinds this schema reads differently (`thinking` would
//! render as prose, captioned images as errors, `task` calls not at all), and
//! its docs carry Forge's command ledger and sync history. Each transcript is
//! re-written into a fresh doc in this schema, keeping message ids, and saved
//! at cursor 0 — the born-chat2 shape [`crate::local_import`] uses, so the
//! first room join pushes it whole.
//!
//! The source is only read, inside one read-only SQLite transaction, so a
//! running Forge keeps working and every row and doc comes from the same
//! instant. Forge's uploads are copied under this profile's uploads root
//! (`forge/`) and transcript paths rewritten to match, so nothing points back
//! into the Forge data dir afterwards.
//!
//! Spaces and chats that already have a row here are skipped: a later run
//! brings across only chats that are new since the last one. Subagent
//! transcripts (Forge's `children`) are not imported; their spawn chips are.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use loro::{LoroDoc, ToJson};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zeron_doc::{
    MessagePart, MessageRole, MessageStatus, REGISTRY_DOC_ID, RegistryDoc, SessionDoc,
    SessionMessageEntry,
};
use zeron_proto::{Chat, ToolCall};
use zeron_rpc::{RpcError, RpcReply, parse_params};

use crate::EngineError;
use crate::chat2_host::CHAT2_DOC_EPOCH;
use crate::doc_host::DocHost;
use crate::uploads::Uploads;
use crate::workspace_host::WorkspaceHost;

pub mod methods {
    /// `ForgeImportRequest` → `ForgeImportSummary` of what an import would
    /// bring across; writes nothing.
    pub const PREVIEW_FORGE_IMPORT: &str = "PreviewForgeImport";
    /// `ForgeImportRequest` → `ForgeImportSummary`.
    pub const IMPORT_FORGE_WORKSPACE: &str = "ImportForgeWorkspace";
}

pub fn handles(method: &str) -> bool {
    matches!(
        method,
        methods::PREVIEW_FORGE_IMPORT | methods::IMPORT_FORGE_WORKSPACE
    )
}

/// Devices only Forge had: its Grok bot hosted chats no engine here can run.
const SKIPPED_DEVICES: &[&str] = &["grok-bot"];
/// Where Forge's uploads land, under this profile's uploads root.
const UPLOADS_SUBDIR: &str = "forge";

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgeImportRequest {
    /// Forge's data dir; `~/.comet-native` when absent.
    #[serde(default)]
    pub source: Option<PathBuf>,
    #[serde(default)]
    pub skip_archived: bool,
    /// Import at most this many chats, most recently active first.
    #[serde(default)]
    pub limit: Option<usize>,
    /// Only chats hosted by these devices; every chat when empty. Each host
    /// importing its own chats from its own store brings each transcript
    /// across exactly once, from its most complete copy.
    #[serde(default)]
    pub hosted_by: Vec<String>,
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgeImportSummary {
    pub source: String,
    pub dry_run: bool,
    pub spaces_imported: usize,
    pub spaces_skipped: usize,
    pub chats_imported: usize,
    /// Chats that already have a row here.
    pub chats_skipped: usize,
    /// Rows imported without a transcript: Forge had no doc for them.
    pub chats_without_transcript: usize,
    pub messages: usize,
    pub uploads_copied: usize,
    /// Forge part kinds with no counterpart here, by kind.
    pub dropped_parts: BTreeMap<String, usize>,
    pub errors: Vec<String>,
}

pub async fn handle_rpc(
    workspace: &WorkspaceHost,
    docs: &DocHost,
    uploads: &Uploads,
    method: &str,
    params: Value,
) -> Result<RpcReply, RpcError> {
    let request: ForgeImportRequest = parse_params(params)?;
    let dry_run = method == methods::PREVIEW_FORGE_IMPORT;
    let (workspace, docs, uploads) = (workspace.clone(), docs.clone(), uploads.clone());
    let summary =
        tokio::task::spawn_blocking(move || run(&workspace, &docs, &uploads, &request, dry_run))
            .await
            .map_err(|e| RpcError::Failed(e.to_string()))?
            .map_err(|e| RpcError::Failed(e.to_string()))?;
    RpcReply::value(&summary)
}

/// Import (or, with `dry_run`, count) everything in the Forge workspace that
/// is not here yet.
pub fn run(
    workspace: &WorkspaceHost,
    docs: &DocHost,
    uploads: &Uploads,
    request: &ForgeImportRequest,
    dry_run: bool,
) -> Result<ForgeImportSummary, EngineError> {
    let root = request
        .source
        .clone()
        .unwrap_or_else(|| crate::repos::home_dir().join(".comet-native"));
    let source = Source::open(&root)?;
    let mut summary = ForgeImportSummary {
        source: root.display().to_string(),
        dry_run,
        ..Default::default()
    };
    let registry = source
        .snapshot(REGISTRY_DOC_ID)?
        .ok_or_else(|| EngineError::Other(format!("no Forge registry in {}", root.display())))?;
    let registry = RegistryDoc::from_bytes(&registry, workspace.device_id())?;

    for space in registry.read_spaces()? {
        if workspace.space(&space.id)?.is_some() {
            summary.spaces_skipped += 1;
        } else if !dry_run && let Err(err) = workspace.import_space_row(&space) {
            summary.errors.push(format!("space {}: {err}", space.id));
        } else {
            summary.spaces_imported += 1;
        }
    }

    let mut chats: Vec<Chat> = registry
        .read_chats()?
        .into_iter()
        .filter(|chat| !SKIPPED_DEVICES.contains(&chat.device_id.as_str()))
        .filter(|chat| !(request.skip_archived && chat.archived))
        .filter(|chat| request.hosted_by.is_empty() || request.hosted_by.contains(&chat.device_id))
        .collect();
    chats.sort_by_key(|chat| std::cmp::Reverse(chat.last_message_at.unwrap_or(chat.created_at)));
    chats.truncate(request.limit.unwrap_or(usize::MAX));

    let copied_uploads = uploads.dir().join(UPLOADS_SUBDIR);
    let rewrite = Rewrite::new(&root.join("uploads"), &copied_uploads);
    for chat in &chats {
        if workspace.chat(&chat.id)?.is_some() {
            summary.chats_skipped += 1;
            continue;
        }
        match import_chat(
            workspace,
            docs,
            &source,
            &rewrite,
            chat,
            dry_run,
            &mut summary,
        ) {
            Ok(()) => summary.chats_imported += 1,
            Err(err) => summary.errors.push(format!("chat {}: {err}", chat.id)),
        }
    }
    summary.uploads_copied = copy_new_files(&root.join("uploads"), &copied_uploads, dry_run)?;
    Ok(summary)
}

/// Doc first, row last: a row is what makes the chat visible, so it must not
/// appear ahead of its transcript.
fn import_chat(
    workspace: &WorkspaceHost,
    docs: &DocHost,
    source: &Source,
    rewrite: &Rewrite,
    chat: &Chat,
    dry_run: bool,
    summary: &mut ForgeImportSummary,
) -> Result<(), EngineError> {
    match source.snapshot(&chat.id)? {
        Some(bytes) => {
            let entries = transcript(&bytes, rewrite, &mut summary.dropped_parts)?;
            summary.messages += entries.len();
            if !dry_run && !docs.store().has_snapshot(&chat.id)? {
                save_doc(docs, &chat.id, &entries)?;
            }
        }
        None => summary.chats_without_transcript += 1,
    }
    if !dry_run {
        let mut row = chat.clone();
        row.room_gen = Some(CHAT2_DOC_EPOCH);
        workspace.import_chat_row(&row)?;
    }
    Ok(())
}

fn save_doc(
    docs: &DocHost,
    chat_id: &str,
    entries: &[SessionMessageEntry],
) -> Result<(), EngineError> {
    let doc = SessionDoc::init(chat_id)?;
    for entry in entries {
        doc.push_message(entry)?;
    }
    let bytes = doc.export_snapshot()?;
    docs.store()
        .save_snapshot_with_cursor(chat_id, &bytes, 0, CHAT2_DOC_EPOCH)?;
    Ok(())
}

/// Forge's account store, read-only, pinned to one read transaction.
struct Source {
    conn: Connection,
}

impl Source {
    fn open(root: &Path) -> Result<Self, EngineError> {
        let store = Self::store_path(root)?;
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(&store, flags).map_err(sql_err)?;
        conn.execute_batch("BEGIN").map_err(sql_err)?;
        Ok(Self { conn })
    }

    /// `orgs/<org>/<user>/docs.sqlite3`. A data dir that signed in more than
    /// once keeps a store per account; the largest is the one Forge used.
    fn store_path(root: &Path) -> Result<PathBuf, EngineError> {
        let dirs = |dir: &Path| -> Vec<PathBuf> {
            std::fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect()
        };
        dirs(&root.join("orgs"))
            .iter()
            .flat_map(|org| dirs(org))
            .map(|user| user.join("docs.sqlite3"))
            .filter_map(|path| Some((std::fs::metadata(&path).ok()?.len(), path)))
            .max()
            .map(|(_, path)| path)
            .ok_or_else(|| EngineError::Other(format!("no Forge workspace in {}", root.display())))
    }

    fn snapshot(&self, doc_id: &str) -> Result<Option<Vec<u8>>, EngineError> {
        self.conn
            .query_row(
                "SELECT bytes FROM snapshots WHERE doc_id = ?1",
                [doc_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql_err)
    }
}

fn sql_err(err: rusqlite::Error) -> EngineError {
    EngineError::Other(format!("Forge store: {err}"))
}

/// Text rewrites a Forge transcript needs to read right here.
struct Rewrite {
    uploads_from: String,
    uploads_to: String,
}

impl Rewrite {
    fn new(from: &Path, to: &Path) -> Self {
        let dir = |path: &Path| format!("{}/", path.display());
        Self {
            uploads_from: dir(from),
            uploads_to: dir(to),
        }
    }

    fn path(&self, path: &str) -> String {
        match path.strip_prefix(&self.uploads_from) {
            Some(rest) => format!("{}{rest}", self.uploads_to),
            None => path.to_string(),
        }
    }

    /// Mention links take this build's schemes; upload paths follow the copy.
    fn text(&self, text: &str) -> String {
        text.replace("](comet-file:", "](zeron-file:")
            .replace("](comet-chat:", "](zeron-chat:")
            .replace(&self.uploads_from, &self.uploads_to)
    }
}

fn transcript(
    bytes: &[u8],
    rewrite: &Rewrite,
    dropped: &mut BTreeMap<String, usize>,
) -> Result<Vec<SessionMessageEntry>, EngineError> {
    let doc = LoroDoc::new();
    doc.import(bytes)
        .map_err(|err| EngineError::Other(format!("Forge doc: {err}")))?;
    let Value::Array(messages) = doc.get_list("messages").get_deep_value().to_json_value() else {
        return Ok(Vec::new());
    };
    Ok(messages
        .iter()
        .filter_map(|raw| entry(raw, rewrite, dropped))
        .collect())
}

fn entry(
    raw: &Value,
    rewrite: &Rewrite,
    dropped: &mut BTreeMap<String, usize>,
) -> Option<SessionMessageEntry> {
    let role: MessageRole = serde_json::from_value(raw.get("role")?.clone()).ok()?;
    let status = raw
        .get("status")
        .and_then(|status| serde_json::from_value(status.clone()).ok())
        // No run here will finish a turn Forge was still streaming.
        .map(|status| match status {
            MessageStatus::Streaming => MessageStatus::Aborted,
            other => other,
        });
    Some(SessionMessageEntry {
        id: raw.get("id")?.as_str()?.to_string(),
        role,
        parts: raw
            .get("parts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .flat_map(|part| self::part(part, rewrite, dropped))
            .collect(),
        created_at: raw.get("createdAt")?.as_i64()?,
        device_id: raw.get("deviceId")?.as_str()?.to_string(),
        status,
        continuation_of: string(raw, "continuationOf"),
        duration_ms: raw.get("durationMs").and_then(Value::as_i64),
    })
}

fn part(raw: &Value, rewrite: &Rewrite, dropped: &mut BTreeMap<String, usize>) -> Vec<MessagePart> {
    let id = string(raw, "id").unwrap_or_default();
    let text = string(raw, "text").unwrap_or_default();
    let kind = raw.get("kind").and_then(Value::as_str).unwrap_or_default();
    match kind {
        "text" => vec![MessagePart::Text {
            id,
            text: rewrite.text(&text),
        }],
        "thinking" => vec![MessagePart::Reasoning { id, text }],
        "tool" => vec![MessagePart::Tool {
            id,
            call: tool_call(raw.get("call")),
            is_error: raw.get("isError").and_then(Value::as_bool).unwrap_or(false),
            resolved: raw.get("isError").is_some_and(Value::is_boolean),
            output: string(raw, "output"),
            diff: None,
            output_ref: None,
            output_bytes: None,
            diff_ref: None,
            diff_stats: None,
            subagent_ref: None,
            subagent_status: None,
            subagent_tail: None,
            exit_code: None,
            output_truncated: false,
            output_lines: None,
            preview_paths: Vec::new(),
            review: None,
            chats: Vec::new(),
        }],
        "image" => image(raw, id, text, rewrite),
        "input" => vec![MessagePart::Input {
            request_id: id.clone(),
            id,
            questions: raw
                .get("questions")
                .and_then(|questions| serde_json::from_value(questions.clone()).ok())
                .unwrap_or_default(),
            resolved: raw
                .get("resolved")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            answers: None,
        }],
        "error" => vec![MessagePart::Error {
            id,
            message: string(raw, "message").unwrap_or(text),
        }],
        "secureInput" => {
            let request = raw.get("secureInput");
            let label = request
                .and_then(|r| string(r, "label").or_else(|| string(r, "envVar")))
                .unwrap_or_else(|| "a secret".into());
            let outcome = match raw.get("provided").and_then(Value::as_bool) {
                Some(true) => "provided",
                _ => "not provided",
            };
            vec![MessagePart::Text {
                id,
                text: format!("_Secure input requested: {label} ({outcome})_"),
            }]
        }
        other => {
            *dropped.entry(other.to_string()).or_default() += 1;
            Vec::new()
        }
    }
}

/// Forge-only call kinds keep their input as an unknown call; `task` becomes
/// an `Agent` call so it renders as a subagent spawn.
fn tool_call(raw: Option<&Value>) -> ToolCall {
    let Some(raw) = raw else {
        return ToolCall::Unknown {
            name: "tool".into(),
            input: None,
        };
    };
    if let Ok(call) = serde_json::from_value(raw.clone()) {
        return call;
    }
    let kind = raw.get("kind").and_then(Value::as_str).unwrap_or("tool");
    let name = match (kind, string(raw, "description")) {
        ("task", Some(description)) => format!("Agent: {description}"),
        ("task", None) => "Agent".into(),
        (other, _) => other.to_string(),
    };
    ToolCall::Unknown {
        name,
        input: Some(raw.clone()),
    }
}

/// Forge images carry no file name and may carry a caption; the name here is
/// the file's, and a caption follows as its own text part. Formats the
/// transcript does not draw (Forge showed SVGs) become a note with the path.
fn image(raw: &Value, id: String, caption: String, rewrite: &Rewrite) -> Vec<MessagePart> {
    let Some(path) = string(raw, "path") else {
        return Vec::new();
    };
    let path = rewrite.path(&path);
    let caption = rewrite.text(caption.trim());
    let mime_type = match string(raw, "mimeType").as_deref() {
        Some("image/jpg") => "image/jpeg".to_string(),
        Some(mime) => mime.to_string(),
        None => "image/png".to_string(),
    };
    if !matches!(
        mime_type.as_str(),
        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
    ) {
        let note = format!("`{path}`");
        let text = if caption.is_empty() {
            note
        } else {
            format!("{caption}\n\n{note}")
        };
        return vec![MessagePart::Text { id, text }];
    }
    let name = Path::new(&path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image".into());
    let mut parts = vec![MessagePart::Image {
        id: id.clone(),
        path,
        name,
        mime_type,
    }];
    if !caption.is_empty() {
        parts.push(MessagePart::Text {
            id: format!("{id}-caption"),
            text: caption,
        });
    }
    parts
}

fn string(raw: &Value, key: &str) -> Option<String> {
    raw.get(key).and_then(Value::as_str).map(str::to_string)
}

/// Copy files under `from` that are missing under `to`, keeping relative
/// paths. Symlinks are skipped. Returns how many were (or would be) copied.
fn copy_new_files(from: &Path, to: &Path, dry_run: bool) -> Result<usize, EngineError> {
    let Ok(entries) = std::fs::read_dir(from) else {
        return Ok(0);
    };
    let mut copied = 0;
    for entry in entries.flatten() {
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copied += copy_new_files(&src, &dst, dry_run)?;
        } else if kind.is_file() && !dst.exists() {
            if !dry_run {
                std::fs::create_dir_all(to)?;
                std::fs::copy(&src, &dst)?;
            }
            copied += 1;
        }
    }
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn rewrite() -> Rewrite {
        Rewrite::new(
            Path::new("/Users/me/.comet-native/uploads"),
            Path::new("/Users/me/.zeron/profiles/local/uploads/forge"),
        )
    }

    fn map(raw: Value) -> (Vec<MessagePart>, BTreeMap<String, usize>) {
        let mut dropped = BTreeMap::new();
        (part(&raw, &rewrite(), &mut dropped), dropped)
    }

    #[test]
    fn thinking_becomes_reasoning_and_tags_are_dropped() {
        let (parts, _) =
            map(json!({"id": "th0", "kind": "thinking", "text": "hmm", "durationMs": 2}));
        assert_eq!(
            parts,
            vec![MessagePart::Reasoning {
                id: "th0".into(),
                text: "hmm".into()
            }]
        );
        let (parts, dropped) =
            map(json!({"id": "model0", "kind": "tag", "tag": "model", "text": "Grok"}));
        assert!(parts.is_empty());
        assert_eq!(dropped.get("tag"), Some(&1));
    }

    #[test]
    fn task_calls_render_as_subagent_spawns() {
        let (parts, _) = map(json!({
            "id": "tc1",
            "kind": "tool",
            "isError": false,
            "call": {"kind": "task", "description": "Scout the repo"},
        }));
        let [MessagePart::Tool { call, resolved, .. }] = parts.as_slice() else {
            panic!("one tool part: {parts:?}");
        };
        assert!(resolved);
        assert!(call.is_subagent_spawn(), "{call:?}");
        assert!(matches!(call, ToolCall::Unknown { name, .. } if name == "Agent: Scout the repo"));
    }

    #[test]
    fn known_calls_pass_through_and_unresolved_stays_unresolved() {
        let (parts, _) = map(json!({
            "id": "tc2",
            "kind": "tool",
            "call": {"kind": "exec", "command": "ls"},
        }));
        let [MessagePart::Tool { call, resolved, .. }] = parts.as_slice() else {
            panic!("one tool part: {parts:?}");
        };
        assert!(!resolved);
        assert!(matches!(call, ToolCall::Exec { .. }), "{call:?}");
    }

    #[test]
    fn images_get_a_name_a_caption_and_the_copied_path() {
        let (parts, _) = map(json!({
            "id": "img1",
            "kind": "image",
            "mimeType": "image/png",
            "path": "/Users/me/.comet-native/uploads/shown-ab-shot.png",
            "text": "The settings page",
        }));
        assert_eq!(
            parts,
            vec![
                MessagePart::Image {
                    id: "img1".into(),
                    path: "/Users/me/.zeron/profiles/local/uploads/forge/shown-ab-shot.png".into(),
                    name: "shown-ab-shot.png".into(),
                    mime_type: "image/png".into(),
                },
                MessagePart::Text {
                    id: "img1-caption".into(),
                    text: "The settings page".into(),
                },
            ]
        );
    }

    #[test]
    fn images_the_transcript_cannot_draw_leave_their_path() {
        let (parts, _) = map(json!({
            "id": "img2",
            "kind": "image",
            "mimeType": "image/svg+xml",
            "path": "/Users/me/.comet-native/uploads/shown-cd-logo.svg",
            "text": "Logo",
        }));
        assert_eq!(
            parts,
            vec![MessagePart::Text {
                id: "img2".into(),
                text: "Logo\n\n`/Users/me/.zeron/profiles/local/uploads/forge/shown-cd-logo.svg`"
                    .into(),
            }]
        );
    }

    #[test]
    fn text_takes_this_builds_schemes_and_upload_paths() {
        let (parts, _) = map(json!({
            "id": "t0",
            "kind": "text",
            "text": "see [a.rs](comet-file:/src/a.rs) and [Plan](comet-chat:c-1)\n\
                     /Users/me/.comet-native/uploads/x y.png",
        }));
        assert_eq!(
            parts,
            vec![MessagePart::Text {
                id: "t0".into(),
                text: "see [a.rs](zeron-file:/src/a.rs) and [Plan](zeron-chat:c-1)\n\
                       /Users/me/.zeron/profiles/local/uploads/forge/x y.png"
                    .into(),
            }]
        );
    }

    #[test]
    fn secure_input_leaves_a_note_without_the_secret() {
        let (parts, _) = map(json!({
            "id": "si1",
            "kind": "secureInput",
            "provided": true,
            "resolved": true,
            "secureInput": {"label": "GitHub token", "envVar": "GH_TOKEN", "command": "gh auth"},
        }));
        assert_eq!(
            parts,
            vec![MessagePart::Text {
                id: "si1".into(),
                text: "_Secure input requested: GitHub token (provided)_".into(),
            }]
        );
    }

    #[test]
    fn a_streaming_turn_lands_aborted() {
        let raw = json!({
            "id": "m1",
            "role": "assistant",
            "createdAt": 5,
            "deviceId": "dev",
            "status": "streaming",
            "parts": [{"id": "t0", "kind": "text", "text": "partial"}],
        });
        let entry = entry(&raw, &rewrite(), &mut BTreeMap::new()).expect("entry");
        assert_eq!(entry.status, Some(MessageStatus::Aborted));
        assert_eq!(entry.parts.len(), 1);
    }
}
