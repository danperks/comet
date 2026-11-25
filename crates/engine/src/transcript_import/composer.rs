//! Cursor Glass / IDE composer store: Application Support `state.vscdb`.
//!
//! Conversations live in `composerHeaders` / `composer.composerHeaders` and
//! message text in `cursorDiskKV` keys `bubbleId:{composerId}:{bubbleId}`.
//! Bubble `type` 1 = user, 2 = assistant.

use std::collections::HashSet;
use std::path::Path;

use rusqlite::Connection;
use serde::Deserialize;
use zeron_doc::{MessagePart, MessageRole};

use super::ParsedMessage;
use super::map::{
    cursor_user_parts, first_text, spawn_child_id, text_part, thinking_part, tool_part,
};
use super::state::{ImportedState, Lifecycle, ReadState};

const BUBBLE_USER: i64 = 1;
const BUBBLE_ASSISTANT: i64 = 2;

#[derive(Debug, Clone)]
pub struct ComposerHeader {
    pub composer_id: String,
    pub name: Option<String>,
    pub created_ms: Option<i64>,
    pub last_updated_ms: Option<i64>,
    pub is_subagent: bool,
    pub is_draft: bool,
    pub workspace_path: Option<String>,
    pub bubble_ids: Vec<String>,
    /// True when Glass UI state references this composer (tabs / visibility).
    pub glass_referenced: bool,
    pub state: ImportedState,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeaderJson {
    composer_id: Option<String>,
    name: Option<String>,
    created_at: Option<i64>,
    last_updated_at: Option<i64>,
    #[serde(default)]
    is_subagent: bool,
    #[serde(default)]
    is_draft: bool,
    #[serde(default)]
    subagent_info: Option<serde_json::Value>,
    workspace_identifier: Option<WorkspaceIdent>,
    full_conversation_headers_only: Option<Vec<BubbleHeader>>,
    #[serde(flatten)]
    state: StateJson,
}

/// State fields Cursor writes on both `composerHeaders.value` and the larger
/// `cursorDiskKV` `composerData:` blob.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StateJson {
    has_unread_messages: Option<bool>,
    is_archived: Option<bool>,
    /// A queued tool approval / question the composer is blocked on.
    has_blocking_pending_actions: Option<bool>,
    /// `completed` / `aborted` / `none` on `composerData`.
    status: Option<String>,
    /// Non-empty while the composer is mid-stream.
    generating_bubble_ids: Option<Vec<String>>,
    is_continuation_in_progress: Option<bool>,
}

impl StateJson {
    fn lifecycle(&self) -> Lifecycle {
        if self
            .generating_bubble_ids
            .as_ref()
            .is_some_and(|ids| !ids.is_empty())
            || self.is_continuation_in_progress == Some(true)
        {
            return Lifecycle::Running;
        }
        if self.has_blocking_pending_actions == Some(true) {
            return Lifecycle::Waiting;
        }
        match self.status.as_deref() {
            Some("completed") => Lifecycle::Completed,
            Some("aborted") => Lifecycle::Cancelled,
            Some("error" | "failed") => Lifecycle::Failed,
            // `none` means Cursor never stamped an outcome — not "completed".
            _ => Lifecycle::Unknown,
        }
    }

    fn imported(&self) -> ImportedState {
        let read = match self.has_unread_messages {
            Some(true) => ReadState::Unread,
            Some(false) => ReadState::Read,
            None => ReadState::Unknown,
        };
        let mut state = ImportedState::read(read).with_lifecycle(self.lifecycle());
        if let Some(archived) = self.is_archived {
            state = state.with_archived(archived);
        }
        state
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceIdent {
    id: Option<String>,
    uri: Option<WorkspaceUri>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceUri {
    fs_path: Option<String>,
    path: Option<String>,
    external: Option<String>,
    scheme: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BubbleHeader {
    bubble_id: Option<String>,
}

/// Cursor declares these `value` columns as BLOB but writes most of them as
/// TEXT, and rusqlite's `Vec<u8>` conversion rejects TEXT outright. Reading
/// either representation is the difference between seeing the composer store
/// and silently importing nothing from it.
fn json_bytes(row: &rusqlite::Row<'_>, idx: usize) -> rusqlite::Result<Option<Vec<u8>>> {
    use rusqlite::types::ValueRef;
    Ok(match row.get_ref(idx)? {
        ValueRef::Text(text) => Some(text.to_vec()),
        ValueRef::Blob(blob) => Some(blob.to_vec()),
        _ => None,
    })
}

pub fn open_ro(db: &Path) -> Result<Connection, String> {
    let uri = format!("file:{}?mode=ro", db.display());
    Connection::open_with_flags(
        &uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| format!("open {}: {e}", db.display()))
}

pub fn list_headers(db: &Path) -> Result<Vec<ComposerHeader>, String> {
    let conn = open_ro(db)?;
    let glass_ids = glass_agent_ids(&conn);
    let mut headers = list_from_table(&conn, &glass_ids).unwrap_or_default();
    if headers.is_empty() {
        headers = list_from_item_table(&conn, &glass_ids)?;
    } else {
        // Fill bubble id lists from composerData when the table row has none.
        fill_bubble_ids(&conn, &mut headers);
    }
    fill_run_state(&conn, &mut headers);
    Ok(headers
        .into_iter()
        .filter(|h| !h.is_subagent && !h.is_draft && h.composer_id != "empty-state-draft")
        .collect())
}

fn list_from_table(
    conn: &Connection,
    glass_ids: &HashSet<String>,
) -> Result<Vec<ComposerHeader>, String> {
    let mut stmt = conn
        .prepare(
            "SELECT composerId, workspaceId, createdAt, lastUpdatedAt, isSubagent, value
             FROM composerHeaders",
        )
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, i64>(4).unwrap_or(0),
                json_bytes(row, 5)?,
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for row in rows {
        let (id, workspace_id, created, updated, is_sub, value) = row.map_err(|e| e.to_string())?;
        let parsed = value
            .as_deref()
            .and_then(|bytes| serde_json::from_slice::<HeaderJson>(bytes).ok());
        let bubble_ids = parsed
            .as_ref()
            .and_then(|p| p.full_conversation_headers_only.as_ref())
            .map(|headers| bubble_ids_from(headers))
            .unwrap_or_default();
        let (ws_path, ws_id_json) = parsed
            .as_ref()
            .and_then(|p| p.workspace_identifier.as_ref())
            .map(workspace_from)
            .unwrap_or((None, None));
        out.push(ComposerHeader {
            glass_referenced: glass_ids.contains(&id)
                || workspace_id.as_deref() == Some("empty-window")
                || ws_id_json.as_deref() == Some("empty-window"),
            composer_id: id,
            name: parsed.as_ref().and_then(|p| p.name.clone()),
            created_ms: created.or(parsed.as_ref().and_then(|p| p.created_at)),
            last_updated_ms: updated.or(parsed.as_ref().and_then(|p| p.last_updated_at)),
            is_subagent: is_sub != 0
                || parsed
                    .as_ref()
                    .is_some_and(|p| p.is_subagent || p.subagent_info.is_some()),
            is_draft: parsed.as_ref().is_some_and(|p| p.is_draft),
            workspace_path: ws_path,
            bubble_ids,
            state: parsed
                .as_ref()
                .map(|p| p.state.imported())
                .unwrap_or_default(),
        });
    }
    Ok(out)
}

fn list_from_item_table(
    conn: &Connection,
    glass_ids: &HashSet<String>,
) -> Result<Vec<ComposerHeader>, String> {
    let raw = conn
        .query_row(
            "SELECT value FROM ItemTable WHERE key = 'composer.composerHeaders'",
            [],
            |row| json_bytes(row, 0),
        )
        .optional()
        .map_err(|e| e.to_string())?
        .flatten();
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let value: serde_json::Value =
        serde_json::from_slice(&raw).map_err(|e| format!("composer.composerHeaders: {e}"))?;
    let composers = value
        .get("allComposers")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for c in composers {
        let parsed: HeaderJson = serde_json::from_value(c).unwrap_or(HeaderJson {
            composer_id: None,
            name: None,
            created_at: None,
            last_updated_at: None,
            is_subagent: false,
            is_draft: false,
            subagent_info: None,
            workspace_identifier: None,
            full_conversation_headers_only: None,
            state: StateJson::default(),
        });
        let Some(id) = parsed.composer_id.clone() else {
            continue;
        };
        let (ws_path, ws_id) = parsed
            .workspace_identifier
            .as_ref()
            .map(workspace_from)
            .unwrap_or((None, None));
        out.push(ComposerHeader {
            glass_referenced: glass_ids.contains(&id) || ws_id.as_deref() == Some("empty-window"),
            composer_id: id,
            name: parsed.name,
            created_ms: parsed.created_at,
            last_updated_ms: parsed.last_updated_at,
            is_subagent: parsed.is_subagent || parsed.subagent_info.is_some(),
            is_draft: parsed.is_draft,
            workspace_path: ws_path,
            bubble_ids: parsed
                .full_conversation_headers_only
                .as_ref()
                .map(|headers| bubble_ids_from(headers))
                .unwrap_or_default(),
            state: parsed.state.imported(),
        });
    }
    Ok(out)
}

fn fill_bubble_ids(conn: &Connection, headers: &mut [ComposerHeader]) {
    for header in headers.iter_mut() {
        if !header.bubble_ids.is_empty() {
            continue;
        }
        let key = format!("composerData:{}", header.composer_id);
        let raw = conn
            .query_row(
                "SELECT value FROM cursorDiskKV WHERE key = ?1",
                rusqlite::params![key],
                |row| json_bytes(row, 0),
            )
            .optional()
            .ok()
            .flatten()
            .flatten();
        let Some(raw) = raw else {
            continue;
        };
        if let Ok(value) = serde_json::from_slice::<HeaderJson>(&raw) {
            if header.name.is_none() {
                header.name = value.name;
            }
            header.bubble_ids = value
                .full_conversation_headers_only
                .as_ref()
                .map(|headers| bubble_ids_from(headers))
                .unwrap_or_default();
        }
    }
}

/// Half-open `[lo, hi)` bounds for a prefix scan. `cursorDiskKV` runs to ~1.9M
/// rows in a long-lived Cursor Nightly profile, where `key LIKE 'prefix%'`
/// degrades to a full table scan — SQLite only folds LIKE into an index range
/// for NOCASE columns — costing 39 seconds against a few hundred milliseconds
/// for the equivalent range. Our prefixes all end in ASCII `:`.
fn key_prefix_bounds(prefix: &str) -> (String, String) {
    let mut upper = prefix.as_bytes().to_vec();
    match upper.last_mut() {
        Some(last) if *last < u8::MAX => *last += 1,
        _ => upper.push(0xff),
    }
    (
        prefix.to_string(),
        String::from_utf8_lossy(&upper).into_owned(),
    )
}

/// Cursor stores the live run fields (`status`, `generatingBubbleIds`) only on
/// the big `composerData:` blob, which can run to hundreds of KB per chat.
/// Project the handful of fields we need in SQL rather than pulling every blob
/// through the importer. Older SQLite builds without JSON1 just skip this —
/// the header already carried read / archived / blocked.
fn fill_run_state(conn: &Connection, headers: &mut [ComposerHeader]) {
    let Ok(mut stmt) = conn.prepare(
        "SELECT key,
                json_extract(value, '$.status'),
                json_array_length(coalesce(json_extract(value, '$.generatingBubbleIds'), '[]')),
                json_extract(value, '$.isContinuationInProgress'),
                json_extract(value, '$.hasUnreadMessages'),
                json_extract(value, '$.isArchived')
         FROM cursorDiskKV
         WHERE key >= ?1 AND key < ?2 AND json_valid(value)",
    ) else {
        return;
    };
    let (lo, hi) = key_prefix_bounds("composerData:");
    let rows = stmt.query_map(rusqlite::params![lo, hi], |row| {
        Ok((
            row.get::<_, String>(0)?,
            StateJson {
                status: row.get::<_, Option<String>>(1)?,
                generating_bubble_ids: (row.get::<_, Option<i64>>(2)?.unwrap_or(0) > 0)
                    .then(|| vec![String::new()]),
                is_continuation_in_progress: row.get::<_, Option<bool>>(3)?,
                has_unread_messages: row.get::<_, Option<bool>>(4)?,
                is_archived: row.get::<_, Option<bool>>(5)?,
                has_blocking_pending_actions: None,
            },
        ))
    });
    let Ok(rows) = rows else {
        return;
    };
    let by_id: std::collections::HashMap<String, StateJson> = rows
        .flatten()
        .filter_map(|(key, state)| {
            key.strip_prefix("composerData:")
                .map(|id| (id.to_string(), state))
        })
        .collect();
    for header in headers.iter_mut() {
        if let Some(state) = by_id.get(&header.composer_id) {
            header.state = header.state.or(state.imported());
        }
    }
}

fn bubble_ids_from(headers: &[BubbleHeader]) -> Vec<String> {
    headers.iter().filter_map(|h| h.bubble_id.clone()).collect()
}

fn workspace_from(ident: &WorkspaceIdent) -> (Option<String>, Option<String>) {
    let path = ident.uri.as_ref().and_then(|u| {
        if u.scheme.as_deref() == Some("file") {
            u.fs_path.clone().or_else(|| u.path.clone())
        } else {
            u.fs_path.clone().or_else(|| u.external.clone())
        }
    });
    (path, ident.id.clone())
}

fn glass_agent_ids(conn: &Connection) -> HashSet<String> {
    let mut ids = HashSet::new();
    let Ok(mut stmt) = conn
        .prepare("SELECT key FROM ItemTable WHERE key LIKE 'cursor/glass%' OR key LIKE 'glass/%'")
    else {
        return ids;
    };
    let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(0)) else {
        return ids;
    };
    for key in rows.flatten() {
        // cursor/glass.tabs.v2/{workspace}/{agentId}/state.json
        if let Some(rest) = key.strip_prefix("cursor/glass.tabs.v2/") {
            let parts: Vec<&str> = rest.split('/').collect();
            if parts.len() >= 2 && parts[1] != "state.json" {
                ids.insert(parts[1].to_string());
            }
        }
        if let Some(id) = key.strip_prefix("glass/cursor.editorPanelVisibility.agent/") {
            ids.insert(id.to_string());
        }
    }
    ids
}

pub fn load_bubbles(
    db: &Path,
    composer_id: &str,
    bubble_ids: &[String],
) -> Result<Vec<ParsedMessage>, String> {
    let conn = open_ro(db)?;
    let ids: Vec<String> = if bubble_ids.is_empty() {
        // Fallback scan for this composer only.
        let prefix = format!("bubbleId:{composer_id}:");
        let (lo, hi) = key_prefix_bounds(&prefix);
        let mut stmt = conn
            .prepare("SELECT key FROM cursorDiskKV WHERE key >= ?1 AND key < ?2")
            .map_err(|e| e.to_string())?;
        stmt.query_map(rusqlite::params![lo, hi], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?
            .flatten()
            .filter_map(|k| k.strip_prefix(&prefix).map(str::to_string))
            .collect()
    } else {
        bubble_ids.to_vec()
    };
    let mut out = Vec::new();
    for (ix, bubble_id) in ids.iter().enumerate() {
        let key = format!("bubbleId:{composer_id}:{bubble_id}");
        let raw = conn
            .query_row(
                "SELECT value FROM cursorDiskKV WHERE key = ?1",
                rusqlite::params![key],
                |row| json_bytes(row, 0),
            )
            .optional()
            .map_err(|e| e.to_string())?
            .flatten();
        let Some(raw) = raw else {
            continue;
        };
        if let Some(msg) = parse_bubble(&raw, bubble_id, ix) {
            out.push(msg);
        }
    }
    Ok(out)
}

fn parse_bubble(raw: &[u8], bubble_id: &str, ix: usize) -> Option<ParsedMessage> {
    let value: serde_json::Value = serde_json::from_slice(raw).ok()?;
    let kind = value.get("type").and_then(|v| v.as_i64())?;
    let role = match kind {
        BUBBLE_USER => MessageRole::User,
        BUBBLE_ASSISTANT => MessageRole::Assistant,
        _ => return None,
    };
    let id = if bubble_id.is_empty() {
        format!("bubble-{ix}")
    } else {
        bubble_id.to_string()
    };
    let mut parts = Vec::new();
    let mut spawn_child_ids = Vec::new();
    let capability = value.get("capabilityType").and_then(|v| v.as_i64());
    let thinking_capability = capability == Some(30);
    if role == MessageRole::Assistant {
        if let Some(think) = thinking_text(&value).or_else(|| {
            thinking_capability
                .then(|| {
                    value
                        .get("text")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                })
                .flatten()
        }) {
            parts.push(thinking_part(format!("{id}-th"), think));
        }
        if let Some((part, child)) = tool_from_former(&value, &id) {
            if let Some(child) = child {
                spawn_child_ids.push((part.id().to_string(), child));
            }
            parts.push(part);
        }
    }
    let raw_text = value
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if !raw_text.is_empty() {
        if role == MessageRole::User {
            if let Some(mapped) = cursor_user_parts(raw_text, &id) {
                parts.extend(mapped);
            } else {
                parts.push(text_part(format!("{id}-t"), raw_text));
            }
        } else if !thinking_capability {
            parts.push(text_part(format!("{id}-t"), raw_text));
        }
    }
    if parts.is_empty() {
        return None;
    }
    let created_ms = value
        .get("createdAt")
        .and_then(|v| v.as_str())
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp_millis());
    Some(ParsedMessage {
        id,
        role,
        text: first_text(&parts),
        parts,
        created_ms,
        spawn_child_ids,
    })
}

fn thinking_text(value: &serde_json::Value) -> Option<String> {
    let think = value.get("thinking")?;
    let text = think
        .get("text")
        .and_then(|v| v.as_str())
        .or_else(|| think.as_str())
        .unwrap_or("")
        .trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

fn tool_from_former(
    value: &serde_json::Value,
    bubble_id: &str,
) -> Option<(MessagePart, Option<String>)> {
    let data = value.get("toolFormerData")?;
    let name = data.get("name").and_then(|v| v.as_str())?;
    let input = parse_tool_input(data.get("params").or_else(|| data.get("rawArgs")));
    let id = data
        .get("toolCallId")
        .and_then(|v| v.as_str())
        .unwrap_or(bubble_id)
        .to_string();
    let mut part = tool_part(id, name, &input);
    if let MessagePart::Tool {
        is_error, resolved, ..
    } = &mut part
    {
        let status = data.get("status").and_then(|v| v.as_str()).unwrap_or("");
        *is_error = status == "error" || data.get("error").is_some();
        *resolved = !status.is_empty() || data.get("result").is_some();
    }
    Some((part, spawn_child_id(name, &input)))
}

fn parse_tool_input(raw: Option<&serde_json::Value>) -> serde_json::Value {
    match raw {
        Some(serde_json::Value::String(s)) => {
            serde_json::from_str(s).unwrap_or(serde_json::json!({}))
        }
        Some(v) if !v.is_null() => v.clone(),
        _ => serde_json::json!({}),
    }
}

trait OptionalQuery<T> {
    fn optional(self) -> rusqlite::Result<Option<T>>;
}

impl<T> OptionalQuery<T> for rusqlite::Result<T> {
    fn optional(self) -> rusqlite::Result<Option<T>> {
        match self {
            Ok(v) => Ok(Some(v)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Field names taken from a live `composerHeaders.value` row.
    fn header_state(json: &str) -> ImportedState {
        serde_json::from_str::<HeaderJson>(json)
            .expect("header parses")
            .state
            .imported()
    }

    #[test]
    fn header_json_carries_read_archived_and_blocked() {
        let quiet = header_state(
            r#"{"composerId":"c1","name":"Refunds","hasUnreadMessages":false,
                "isArchived":false,"hasBlockingPendingActions":false,"isDraft":false}"#,
        );
        assert_eq!(quiet.read, ReadState::Read);
        assert_eq!(quiet.archived, Some(false));
        assert_eq!(quiet.lifecycle, Lifecycle::Unknown);

        let unread = header_state(r#"{"composerId":"c2","hasUnreadMessages":true}"#);
        assert_eq!(unread.read, ReadState::Unread);

        let archived = header_state(r#"{"composerId":"c3","isArchived":true}"#);
        assert_eq!(archived.archived, Some(true));

        let blocked = header_state(r#"{"composerId":"c4","hasBlockingPendingActions":true}"#);
        assert_eq!(blocked.lifecycle, Lifecycle::Waiting);

        // A header that predates these fields must not claim to know anything.
        let bare = header_state(r#"{"composerId":"c5","name":"Old"}"#);
        assert_eq!(bare.read, ReadState::Unknown);
        assert_eq!(bare.archived, None);
    }

    #[test]
    fn composer_data_status_maps_to_a_lifecycle() {
        for (json, want) in [
            (r#"{"status":"completed"}"#, Lifecycle::Completed),
            (r#"{"status":"aborted"}"#, Lifecycle::Cancelled),
            // Cursor's placeholder — an outcome it never stamped.
            (r#"{"status":"none"}"#, Lifecycle::Unknown),
            (
                r#"{"status":"none","generatingBubbleIds":["b1"]}"#,
                Lifecycle::Running,
            ),
            (
                r#"{"status":"completed","isContinuationInProgress":true}"#,
                Lifecycle::Running,
            ),
        ] {
            let state: StateJson = serde_json::from_str(json).expect("state parses");
            assert_eq!(state.lifecycle(), want, "{json}");
        }
    }

    #[test]
    fn prefix_bounds_cover_exactly_the_prefix() {
        let (lo, hi) = key_prefix_bounds("composerData:");
        assert_eq!(lo, "composerData:");
        assert_eq!(hi, "composerData;");
        assert!(lo.as_str() <= "composerData:abc" && "composerData:abc" < hi.as_str());
        assert!("composerData" < lo.as_str());
        assert!(hi.as_str() <= "composerDatax");
    }

    #[test]
    fn parses_user_bubble() {
        let raw = br#"{"type":1,"text":"How does refund processing work?","createdAt":"2026-06-15T09:23:46.573Z","bubbleId":"b1"}"#;
        let msg = parse_bubble(raw, "b1", 0).unwrap();
        assert_eq!(msg.role, MessageRole::User);
        assert!(msg.text.contains("refund"));
        assert!(msg.created_ms.is_some());
    }

    #[test]
    fn skips_empty_assistant_tool_bubbles() {
        let raw = br#"{"type":2,"text":"","bubbleId":"b2"}"#;
        assert!(parse_bubble(raw, "b2", 1).is_none());
    }

    #[test]
    fn keeps_thinking_and_tool_bubbles() {
        let think =
            br#"{"type":2,"text":"","thinking":{"text":"Look at refunds."},"bubbleId":"b3"}"#;
        let msg = parse_bubble(think, "b3", 0).unwrap();
        assert!(matches!(
            &msg.parts[0],
            MessagePart::Reasoning { text, .. } if text == "Look at refunds."
        ));
        assert!(
            !msg.parts
                .iter()
                .any(|p| matches!(p, MessagePart::Text { .. }))
        );
        let tool = br#"{"type":2,"text":"","toolFormerData":{"toolCallId":"t1","name":"read_file_v2","status":"completed","params":"{\"path\":\"a.rs\"}"},"bubbleId":"b4"}"#;
        let msg = parse_bubble(tool, "b4", 1).unwrap();
        assert!(matches!(&msg.parts[0], MessagePart::Tool { .. }));
        let cap30 = br#"{"type":2,"capabilityType":30,"text":"Inspect the refund handler.","bubbleId":"b5"}"#;
        let msg = parse_bubble(cap30, "b5", 2).unwrap();
        assert!(matches!(
            &msg.parts[0],
            MessagePart::Reasoning { text, .. } if text == "Inspect the refund handler."
        ));
        assert!(
            !msg.parts
                .iter()
                .any(|p| matches!(p, MessagePart::Text { .. }))
        );
    }
}
