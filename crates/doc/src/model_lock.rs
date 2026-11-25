//! Transcript-derived model locks.
//!
//! Cursor permanently downgrades a conversation after this safety notice. The
//! notice remains in the session doc, so it is the durable source of truth:
//! every client and a restarted host can derive the same lock without adding a
//! second synced flag that could drift from the transcript.

use crate::{MessagePart, MessageRole, SessionMessageEntry};

pub const OPUS_SAFETY_FILTER_NOTICE: &str = "Claude Opus 5.5 hit a safety filter, and the conversation was automatically switched to Claude Opus 4.8. Start a new conversation to continue with Claude Opus 5.5, or continue this conversation with Claude Opus 4.8.";
pub const OPUS_SAFETY_FALLBACK_MODEL_ID: &str = "claude-opus-4-8";
pub const OPUS_SAFETY_FALLBACK_MODEL_LABEL: &str = "Opus 4.8";

/// Whether one assistant entry carries Cursor's permanent safety downgrade.
///
/// Only assistant text counts. A user pasting or discussing the notice must
/// not irreversibly lock their own conversation. Adjacent text parts are
/// treated as one stream so an imported or split message still matches.
pub fn entry_has_opus_safety_filter_lock(entry: &SessionMessageEntry) -> bool {
    if entry.role != MessageRole::Assistant {
        return false;
    }

    let mut adjacent_text = String::new();
    for part in &entry.parts {
        match part {
            MessagePart::Text { text, .. } => {
                adjacent_text.push_str(text);
                if adjacent_text.contains(OPUS_SAFETY_FILTER_NOTICE) {
                    return true;
                }
            }
            _ => adjacent_text.clear(),
        }
    }
    false
}

/// Whether the chat is permanently pinned to the safety fallback model.
pub fn has_opus_safety_filter_lock(entries: &[SessionMessageEntry]) -> bool {
    entries.iter().any(entry_has_opus_safety_filter_lock)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(role: MessageRole, parts: Vec<MessagePart>) -> SessionMessageEntry {
        SessionMessageEntry {
            id: "m1".into(),
            role,
            parts,
            created_at: 0,
            device_id: "dev".into(),
            status: None,
            continuation_of: None,
            duration_ms: None,
        }
    }

    fn text(id: &str, value: &str) -> MessagePart {
        MessagePart::Text {
            id: id.into(),
            text: value.into(),
        }
    }

    #[test]
    fn assistant_notice_locks_the_chat_even_when_split_across_text_parts() {
        let split = OPUS_SAFETY_FILTER_NOTICE.len() / 2;
        let message = entry(
            MessageRole::Assistant,
            vec![
                text("t1", &OPUS_SAFETY_FILTER_NOTICE[..split]),
                text("t2", &OPUS_SAFETY_FILTER_NOTICE[split..]),
            ],
        );
        assert!(entry_has_opus_safety_filter_lock(&message));
        assert!(has_opus_safety_filter_lock(&[message]));
    }

    #[test]
    fn quoted_notice_from_the_user_does_not_lock_the_chat() {
        let message = entry(
            MessageRole::User,
            vec![text("t1", OPUS_SAFETY_FILTER_NOTICE)],
        );
        assert!(!has_opus_safety_filter_lock(&[message]));
    }

    #[test]
    fn text_separated_by_a_non_text_part_does_not_form_a_notice() {
        let split = OPUS_SAFETY_FILTER_NOTICE.len() / 2;
        let message = entry(
            MessageRole::Assistant,
            vec![
                text("t1", &OPUS_SAFETY_FILTER_NOTICE[..split]),
                MessagePart::Error {
                    id: "e1".into(),
                    message: "interruption".into(),
                },
                text("t2", &OPUS_SAFETY_FILTER_NOTICE[split..]),
            ],
        );
        assert!(!entry_has_opus_safety_filter_lock(&message));
    }
}
