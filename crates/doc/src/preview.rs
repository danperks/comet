//! Bounded transcript preview for the chat2 `/tail` sidecar.
//!
//! The legacy tail was the last 64 joined messages verbatim, so a whale chat's
//! tail could carry megabytes of tool calls and reasoning. The preview is what
//! a mobile reader paints before the authoritative doc hydrates: the most
//! recent messages with tool and reasoning parts dropped and long text cut, under
//! a hard byte budget. It is display-only — never imported into Loro and never
//! advancing a chat2 cursor. Every legacy [`crate::SessionTail`] field is kept,
//! so older readers of the same slot still parse it.

use serde::{Deserialize, Serialize};

use crate::constants::SESSION_SCHEMA_VERSION;
use crate::parts::MessagePart;
use crate::schema::{
    DocError, MessageRole, SessionDoc, SessionMessageEntry, join_continuation_entries,
};

/// Fast-paint preview: roughly twelve user/assistant turns.
pub const PREVIEW_MESSAGE_COUNT: usize = 24;
/// Hard JSON budget for the preview sidecar.
pub const PREVIEW_BYTE_BUDGET: usize = 256 * 1024;
/// `previewVersion` of the bounded shape; readers treat an absent version as
/// the legacy full tail.
pub const PREVIEW_VERSION: u32 = 2;

const USER_TEXT_MAX: usize = 32 * 1024;
const ASSISTANT_TEXT_MAX: usize = 4 * 1024;
const ERROR_TEXT_MAX: usize = 4 * 1024;
const PARTS_PER_ENTRY_MAX: usize = 48;
/// Room left under [`PREVIEW_BYTE_BUDGET`] for the envelope and JSON escaping.
const ENVELOPE_RESERVE: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPreview {
    pub preview_version: u32,
    pub chat_id: String,
    pub schema_version: u32,
    pub messages: Vec<SessionMessageEntry>,
    pub total_messages: usize,
    pub updated_at: i64,
    /// Earlier messages were left out.
    pub truncated: bool,
}

/// Materialize the preview: the last [`PREVIEW_MESSAGE_COUNT`] joined
/// messages, compacted, newest kept first when the byte budget runs out.
pub fn materialize_preview(doc: &SessionDoc, now: i64) -> Result<SessionPreview, DocError> {
    let all = join_continuation_entries(doc.read_entries()?);
    let total = all.len();
    let start = total.saturating_sub(PREVIEW_MESSAGE_COUNT);
    let budget = PREVIEW_BYTE_BUDGET.saturating_sub(ENVELOPE_RESERVE);
    let mut kept = Vec::new();
    let mut bytes = 0usize;
    for entry in all.into_iter().skip(start).rev().map(compact_entry) {
        let entry_bytes = serde_json::to_vec(&entry).map_or(0, |v| v.len());
        if !kept.is_empty() && bytes.saturating_add(entry_bytes) > budget {
            break;
        }
        bytes = bytes.saturating_add(entry_bytes);
        kept.push(entry);
    }
    kept.reverse();
    Ok(SessionPreview {
        preview_version: PREVIEW_VERSION,
        chat_id: doc.chat_id().unwrap_or_default(),
        schema_version: SESSION_SCHEMA_VERSION,
        truncated: kept.len() < total,
        messages: kept,
        total_messages: total,
        updated_at: now,
    })
}

/// Part ids are preserved, so a reader swapping the preview for the full doc
/// keeps the identity of every row it already painted.
fn compact_entry(mut entry: SessionMessageEntry) -> SessionMessageEntry {
    let text_max = if entry.role == MessageRole::User {
        USER_TEXT_MAX
    } else {
        ASSISTANT_TEXT_MAX
    };
    let mut parts: Vec<MessagePart> = std::mem::take(&mut entry.parts)
        .into_iter()
        .filter_map(|part| match part {
            MessagePart::Tool { .. } | MessagePart::Reasoning { .. } => None,
            MessagePart::Text { id, text } => Some(MessagePart::Text {
                id,
                text: truncate_utf8(&text, text_max),
            }),
            MessagePart::Error { id, message } => Some(MessagePart::Error {
                id,
                message: truncate_utf8(&message, ERROR_TEXT_MAX),
            }),
            other => Some(other),
        })
        .collect();
    if parts.len() > PARTS_PER_ENTRY_MAX {
        parts = parts.split_off(parts.len() - PARTS_PER_ENTRY_MAX);
    }
    entry.parts = parts;
    entry.continuation_of = None;
    entry
}

fn truncate_utf8(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_owned();
    }
    let mut end = max_bytes.saturating_sub('…'.len_utf8());
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &value[..end])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parts::MessageStatus;

    fn entry(id: &str, role: MessageRole, parts: Vec<MessagePart>) -> SessionMessageEntry {
        SessionMessageEntry {
            id: id.into(),
            role,
            parts,
            created_at: 1,
            device_id: "dev-a".into(),
            status: Some(MessageStatus::Complete),
            continuation_of: None,
            duration_ms: None,
        }
    }

    fn text(id: &str, text: &str) -> MessagePart {
        MessagePart::Text {
            id: id.into(),
            text: text.into(),
        }
    }

    #[test]
    fn preview_is_bounded_recent_and_drops_tools_and_reasoning() {
        let doc = SessionDoc::init("chat-preview").unwrap();
        for i in 0..30 {
            let body = format!("message {i} {}", "x".repeat(20_000));
            doc.push_message(&entry(
                &format!("m{i}"),
                MessageRole::User,
                vec![text("t0", &body)],
            ))
            .unwrap();
        }
        let tool: MessagePart = serde_json::from_value(serde_json::json!({
            "kind": "tool",
            "id": "tool0",
            "call": { "kind": "exec", "command": "ls" },
            "resolved": true,
        }))
        .unwrap();
        doc.push_message(&entry(
            "answer",
            MessageRole::Assistant,
            vec![
                MessagePart::Reasoning {
                    id: "thought".into(),
                    text: "private reasoning".repeat(10_000),
                },
                tool,
                text("text", &"final answer ".repeat(1_000)),
            ],
        ))
        .unwrap();

        let preview = materialize_preview(&doc, 100).unwrap();
        let encoded = serde_json::to_vec(&preview).unwrap();
        // Served from the legacy `/tail` slot: every SessionTail field stays.
        let object: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
        for key in [
            "chatId",
            "schemaVersion",
            "messages",
            "totalMessages",
            "updatedAt",
        ] {
            assert!(object.get(key).is_some(), "missing legacy tail field {key}");
        }
        assert_eq!(object["previewVersion"], PREVIEW_VERSION);
        assert_eq!(preview.chat_id, "chat-preview");
        assert_eq!(preview.total_messages, 31);
        assert!(preview.truncated);
        assert!(preview.messages.len() <= PREVIEW_MESSAGE_COUNT);
        assert!(encoded.len() <= PREVIEW_BYTE_BUDGET);

        let last = preview.messages.last().unwrap();
        assert_eq!(last.id, "answer");
        assert_eq!(last.parts.len(), 1);
        let MessagePart::Text { id, text } = &last.parts[0] else {
            panic!("expected the answer text, got {:?}", last.parts[0]);
        };
        assert_eq!(id, "text");
        assert!(text.len() <= ASSISTANT_TEXT_MAX && text.ends_with('…'));
    }

    #[test]
    fn small_chat_preview_is_complete() {
        let doc = SessionDoc::init("chat-small").unwrap();
        doc.push_message(&entry("u1", MessageRole::User, vec![text("t0", "hi")]))
            .unwrap();
        doc.push_message(&entry(
            "a1",
            MessageRole::Assistant,
            vec![text("t0", "hello")],
        ))
        .unwrap();
        let preview = materialize_preview(&doc, 7).unwrap();
        assert!(!preview.truncated);
        assert_eq!(preview.updated_at, 7);
        assert_eq!(
            preview
                .messages
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>(),
            ["u1", "a1"]
        );
    }

    #[test]
    fn truncation_respects_char_boundaries() {
        let cut = truncate_utf8(&"é".repeat(100), 11);
        assert!(cut.len() <= 11);
        assert!(cut.ends_with('…'));
        assert_eq!(truncate_utf8("short", 11), "short");
    }
}
