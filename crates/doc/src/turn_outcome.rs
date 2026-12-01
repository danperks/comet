//! What a finished turn left behind — the read behind the composer's two
//! recovery affordances.
//!
//! A run that ends without saying anything has swallowed a prompt: the send
//! looked like it worked, the spinner ran, and the transcript is exactly as it
//! was. That prompt goes back in the box to be edited. A run the user STOPPED
//! mid-answer is the opposite case: there is a partial answer on screen, so the
//! composer offers to continue it.
//!
//! Both are the same question — "did this turn put anything in front of the
//! user?" — so they share one predicate.

use crate::parts::{MessagePart, MessageStatus};
use crate::schema::{MessageRole, SessionMessageEntry};

/// How long a settled run gets to produce the turn the registry says it
/// finished. The session doc and the registry ride different rooms, so Idle can
/// land ahead of the last transcript row — calling a turn silent the instant
/// the status flips would type the prompt back over an answer that was one
/// packet away.
pub const RECOVERY_GRACE_MS: u64 = 1_500;

/// Did the turn opened by `user_message_id` show the user anything?
///
/// `None` means "not knowable yet": the host writes the user entry as it
/// dispatches, so an id missing from the transcript means the frame carrying
/// that turn hasn't landed — not that the turn was silent.
pub fn produced_output(entries: &[SessionMessageEntry], user_message_id: &str) -> Option<bool> {
    let anchor = entries
        .iter()
        .rposition(|entry| entry.id == user_message_id)?;
    Some(
        entries[anchor + 1..]
            .iter()
            .filter(|entry| entry.role != MessageRole::User)
            .any(|entry| entry.parts.iter().any(is_output)),
    )
}

/// The stopped turn at the tail of the transcript, when there is one to
/// continue.
///
/// An interrupt stamps the streaming entry `Aborted` and appends nothing after
/// it, so the tail IS the record of the stop (a crash-recovered run is stamped
/// the same way). A turn stopped before it said anything leaves nothing to
/// continue — that prompt comes back to the composer instead.
pub fn interrupted_tail(entries: &[SessionMessageEntry]) -> Option<&SessionMessageEntry> {
    let last = entries.last()?;
    (last.role == MessageRole::Assistant
        && last.status == Some(MessageStatus::Aborted)
        && last.parts.iter().any(is_output))
    .then_some(last)
}

/// Parts that render as something the user can read.
///
/// An error chip is a report that the turn failed, not an answer to the prompt:
/// a turn that only errored has still said nothing about what was asked, so it
/// counts as silent and the prompt goes back.
pub fn is_output(part: &MessagePart) -> bool {
    match part {
        MessagePart::Text { text, .. } | MessagePart::Reasoning { text, .. } => {
            !text.trim().is_empty()
        }
        MessagePart::Tool { .. }
        | MessagePart::Input { .. }
        | MessagePart::Image { .. }
        | MessagePart::Visual { .. } => true,
        MessagePart::Error { .. } | MessagePart::Fork { .. } | MessagePart::Switch { .. } => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeron_proto::ToolCall;

    #[test]
    fn missing_anchor_is_unknown_rather_than_silent() {
        // Dispatch writes the user entry as it starts the run, so an id that
        // isn't here yet means the frame is still in flight.
        let entries = vec![user("u1", "hello")];
        assert_eq!(produced_output(&entries, "u2"), None);
    }

    #[test]
    fn nothing_after_the_prompt_is_silence() {
        let entries = vec![user("u1", "hello")];
        assert_eq!(produced_output(&entries, "u1"), Some(false));
    }

    #[test]
    fn an_error_only_turn_counts_as_silence() {
        // The chip reports that the run failed; it says nothing about the
        // prompt, so the prompt is still worth handing back.
        let entries = vec![
            user("u1", "hello"),
            assistant("a1", MessageStatus::Complete, vec![error("e")]),
        ];
        assert_eq!(produced_output(&entries, "u1"), Some(false));
    }

    #[test]
    fn whitespace_text_counts_as_silence() {
        let entries = vec![
            user("u1", "hello"),
            assistant("a1", MessageStatus::Complete, vec![text("t", "  \n ")]),
        ];
        assert_eq!(produced_output(&entries, "u1"), Some(false));
    }

    #[test]
    fn assistant_text_is_output() {
        let entries = vec![
            user("u1", "hello"),
            assistant(
                "a1",
                MessageStatus::Complete,
                vec![text("t", "Sure — here goes.")],
            ),
        ];
        assert_eq!(produced_output(&entries, "u1"), Some(true));
    }

    #[test]
    fn work_without_words_is_still_output() {
        for part in [tool("t"), reasoning("k", "Looking at the sidebar")] {
            let entries = vec![
                user("u1", "hello"),
                assistant("a1", MessageStatus::Complete, vec![part.clone()]),
            ];
            assert_eq!(
                produced_output(&entries, "u1"),
                Some(true),
                "{part:?} is on screen"
            );
        }
    }

    #[test]
    fn empty_reasoning_is_not_output() {
        let entries = vec![
            user("u1", "hello"),
            assistant("a1", MessageStatus::Complete, vec![reasoning("k", "")]),
        ];
        assert_eq!(produced_output(&entries, "u1"), Some(false));
    }

    #[test]
    fn only_turns_after_the_prompt_count() {
        let entries = vec![
            assistant(
                "a0",
                MessageStatus::Complete,
                vec![text("t0", "earlier answer")],
            ),
            user("u1", "hello"),
        ];
        assert_eq!(produced_output(&entries, "u1"), Some(false));
    }

    #[test]
    fn a_later_prompt_is_measured_from_its_own_entry() {
        let entries = vec![
            user("u1", "hello"),
            assistant(
                "a1",
                MessageStatus::Complete,
                vec![text("t1", "first half")],
            ),
            user("u2", "actually, do it this way"),
            assistant(
                "a2",
                MessageStatus::Complete,
                vec![text("t2", "second half")],
            ),
        ];
        assert_eq!(produced_output(&entries, "u2"), Some(true));
    }

    #[test]
    fn stopped_answer_offers_a_resume() {
        let entries = vec![
            user("u1", "hello"),
            assistant(
                "a1",
                MessageStatus::Aborted,
                vec![text("t", "I started by")],
            ),
        ];
        assert_eq!(
            interrupted_tail(&entries).map(|e| e.id.as_str()),
            Some("a1")
        );
    }

    #[test]
    fn stop_before_any_output_has_nothing_to_continue() {
        // The prompt comes back instead — there is no partial answer to keep.
        let entries = vec![
            user("u1", "hello"),
            assistant("a1", MessageStatus::Aborted, vec![error("e")]),
        ];
        assert!(interrupted_tail(&entries).is_none());
        assert_eq!(produced_output(&entries, "u1"), Some(false));
    }

    #[test]
    fn completed_turn_is_not_resumable() {
        let entries = vec![
            user("u1", "hello"),
            assistant("a1", MessageStatus::Complete, vec![text("t", "all done")]),
        ];
        assert!(interrupted_tail(&entries).is_none());
    }

    #[test]
    fn streaming_turn_is_not_resumable() {
        let entries = vec![
            user("u1", "hello"),
            assistant(
                "a1",
                MessageStatus::Streaming,
                vec![text("t", "working on it")],
            ),
        ];
        assert!(interrupted_tail(&entries).is_none());
    }

    #[test]
    fn an_aborted_turn_stops_being_the_tail_once_something_follows_it() {
        let entries = vec![
            user("u1", "hello"),
            assistant(
                "a1",
                MessageStatus::Aborted,
                vec![text("t", "I started by")],
            ),
            user("u2", "never mind, try this"),
        ];
        assert!(interrupted_tail(&entries).is_none());
    }

    #[test]
    fn empty_transcript_offers_nothing() {
        assert!(interrupted_tail(&[]).is_none());
    }

    fn text(id: &str, body: &str) -> MessagePart {
        MessagePart::Text {
            id: id.into(),
            text: body.into(),
        }
    }

    fn reasoning(id: &str, body: &str) -> MessagePart {
        MessagePart::Reasoning {
            id: id.into(),
            text: body.into(),
        }
    }

    fn error(id: &str) -> MessagePart {
        MessagePart::Error {
            id: id.into(),
            message: "spawn failed".into(),
        }
    }

    fn tool(id: &str) -> MessagePart {
        MessagePart::Tool {
            id: id.into(),
            call: ToolCall::ReadFile {
                path: "src/lib.rs".into(),
            },
            is_error: false,
            resolved: true,
            output: None,
            diff: None,
            output_ref: None,
            output_bytes: None,
            diff_ref: None,
            diff_stats: None,
            subagent_ref: None,
            subagent_status: None,
            subagent_tail: None,
            exit_code: None,
            output_lines: None,
            output_truncated: false,
            preview_paths: Vec::new(),
            review: None,
            chats: Vec::new(),
        }
    }

    fn user(id: &str, body: &str) -> SessionMessageEntry {
        entry(id, MessageRole::User, None, vec![text("t", body)])
    }

    fn assistant(id: &str, status: MessageStatus, parts: Vec<MessagePart>) -> SessionMessageEntry {
        entry(id, MessageRole::Assistant, Some(status), parts)
    }

    fn entry(
        id: &str,
        role: MessageRole,
        status: Option<MessageStatus>,
        parts: Vec<MessagePart>,
    ) -> SessionMessageEntry {
        SessionMessageEntry {
            id: id.into(),
            role,
            parts,
            created_at: 1,
            device_id: "dev".into(),
            status,
            continuation_of: None,
            duration_ms: None,
        }
    }
}
