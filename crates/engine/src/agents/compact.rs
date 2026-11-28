//! Auto-compaction for an Agent's coordinator chat. The chat runs for days on
//! one provider session; once that session is too large to restore (the
//! provider replays it all on `session/load`), the next message starts a
//! fresh session that opens with the newest transcript and a pointer to the
//! agent's memory instead.

use std::path::{Path, PathBuf};

use zeron_doc::{MessagePart, MessageRole, SessionMessageEntry};
use zeron_proto::HarnessId;

/// A stored Grok session larger than this on disk is not resumed.
pub const COMPACT_SESSION_BYTES: u64 = 8 * 1024 * 1024;

/// What a restore failure says (harness ACP/Pi/Muse errors).
const RESTORE_FAILED: &str = "could not restore session";
/// A restore failure that already fell back to a fresh session.
const RESTORE_FELL_BACK: &str = "starting a new session";
/// Grok's `encrypted_content_mismatch` (and the same sentence for a model
/// the catalog can no longer decrypt history for).
const HISTORY_REJECTED: &str = "please start a new session";
const HISTORY_MISMATCH: &str = "encrypted_content";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactReason {
    /// The provider session on disk is over [`COMPACT_SESSION_BYTES`].
    TooLarge(u64),
    /// The chat's latest reply is a failed restore of its session.
    RestoreFailed,
    /// Grok rejected the stored history (encrypted_content mismatch). The
    /// session cannot accept another prompt; the next turn must be fresh.
    HistoryRejected,
}

/// Why `session_id` should be dropped for a fresh compacted session, if it
/// should.
pub fn compact_reason(
    harness: HarnessId,
    cwd: &str,
    session_id: &str,
    entries: &[SessionMessageEntry],
) -> Option<CompactReason> {
    if restore_failed(entries) {
        return Some(CompactReason::RestoreFailed);
    }
    if history_rejected(entries) {
        return Some(CompactReason::HistoryRejected);
    }
    if harness == HarnessId::Grok {
        let bytes = dir_bytes(&grok_session_dir(&grok_home(), cwd, session_id));
        if over_threshold(bytes) {
            return Some(CompactReason::TooLarge(bytes));
        }
    }
    None
}

fn over_threshold(bytes: u64) -> bool {
    bytes > COMPACT_SESSION_BYTES
}

/// The latest non-user entry holds an error saying the session could not
/// be restored (and no fresh session was started in its place).
fn restore_failed(entries: &[SessionMessageEntry]) -> bool {
    entries
        .iter()
        .rev()
        .find(|entry| entry.role != MessageRole::User)
        .is_some_and(|entry| {
            entry.parts.iter().any(|part| {
                matches!(part, MessagePart::Error { message, .. }
                    if message.contains(RESTORE_FAILED) && !message.contains(RESTORE_FELL_BACK))
            })
        })
}

/// The latest non-user entry says this provider session's history cannot
/// be continued.
fn history_rejected(entries: &[SessionMessageEntry]) -> bool {
    entries
        .iter()
        .rev()
        .find(|entry| entry.role != MessageRole::User)
        .is_some_and(|entry| {
            entry.parts.iter().any(|part| match part {
                MessagePart::Error { message, .. } => is_history_rejected(message),
                _ => false,
            })
        })
}

/// Grok's user-facing sentence for `encrypted_content_mismatch`, or the
/// error type itself when that is all that was surfaced.
pub fn is_history_rejected(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains(HISTORY_REJECTED) || lower.contains(HISTORY_MISMATCH)
}

/// Rejected-history errors in the trailing run only: non-user entries walking
/// backward until one that is not a history rejection. An older rejection,
/// then a successful turn, then one new rejection counts as one — the retry
/// is allowed again.
pub fn history_rejected_count(entries: &[SessionMessageEntry]) -> usize {
    let mut count = 0;
    for entry in entries.iter().rev() {
        if entry.role == MessageRole::User {
            continue;
        }
        let rejected = entry.parts.iter().any(|part| {
            matches!(part, MessagePart::Error { message, .. } if is_history_rejected(message))
        });
        if !rejected {
            break;
        }
        count += 1;
    }
    count
}

fn grok_home() -> PathBuf {
    std::env::var_os("GROK_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_default()
                .join(".grok")
        })
}

/// `<grok home>/sessions/<url-encoded cwd>/<session id>`.
fn grok_session_dir(grok_home: &Path, cwd: &str, session_id: &str) -> PathBuf {
    let mut encoded = String::with_capacity(cwd.len() * 3);
    for byte in cwd.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char)
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    grok_home.join("sessions").join(encoded).join(session_id)
}

/// Total size of the files under `dir` (0 when missing).
fn dir_bytes(dir: &Path) -> u64 {
    let Ok(read) = std::fs::read_dir(dir) else {
        return 0;
    };
    read.flatten()
        .map(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => dir_bytes(&entry.path()),
            Ok(_) => entry.metadata().map_or(0, |meta| meta.len()),
            Err(_) => 0,
        })
        .sum()
}

/// The first prompt of a compacted session: why it is fresh, where the
/// agent's state lives, the newest transcript (`history`, already budgeted;
/// `omitted` older messages dropped), then the real prompt.
pub fn compacted_prompt(history: Option<(usize, String)>, prompt: &str) -> String {
    let mut out = String::from(
        "Your context was compacted: this chat's previous provider session grew too long to \
         resume, so this is a new session. Your memory files (MEMORY.md, topics/, and the \
         latest file in journal/ in your home folder) are intact; read them, and call \
         `agent_status`, before continuing. `read_chat` on your own chat has the full history.",
    );
    if let Some((omitted, history)) = history {
        out.push_str("\nThe most recent messages of this chat follow (tool outputs clipped).");
        if omitted > 0 {
            out.push_str(&format!(" ({omitted} earlier messages omitted.)"));
        }
        out.push_str(&format!("\n<conversation>\n{history}\n</conversation>"));
    }
    out.push_str("\n\n");
    out.push_str(prompt);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(role: MessageRole, parts: Vec<MessagePart>) -> SessionMessageEntry {
        SessionMessageEntry {
            id: "e".into(),
            role,
            parts,
            created_at: 0,
            device_id: "d".into(),
            status: None,
            continuation_of: None,
            duration_ms: None,
        }
    }

    fn error(message: &str) -> MessagePart {
        MessagePart::Error {
            id: "x".into(),
            message: message.into(),
        }
    }

    #[test]
    fn compact_triggers() {
        assert!(over_threshold(COMPACT_SESSION_BYTES + 1));
        assert!(!over_threshold(COMPACT_SESSION_BYTES));

        let stuck = vec![
            entry(MessageRole::User, vec![]),
            entry(
                MessageRole::Assistant,
                vec![error(
                    "Grok could not restore session s1; the next message tries again: timeout",
                )],
            ),
            entry(MessageRole::User, vec![]),
        ];
        assert_eq!(
            compact_reason(HarnessId::Codex, "/nowhere", "s1", &stuck),
            Some(CompactReason::RestoreFailed)
        );
        let fell_back = vec![entry(
            MessageRole::Assistant,
            vec![error(
                "Grok could not restore session s1; starting a new session without the previous context: x",
            )],
        )];
        assert!(!restore_failed(&fell_back));
        assert!(!restore_failed(&[]));

        let poisoned = vec![entry(
            MessageRole::Assistant,
            vec![error(
                "Grok: This session's conversation history is incompatible with the current model. Please start a new session.",
            )],
        )];
        assert_eq!(
            compact_reason(HarnessId::Grok, "/nowhere", "s1", &poisoned),
            Some(CompactReason::HistoryRejected)
        );
        assert!(is_history_rejected(
            "invalid-argument: Could not decrypt the provided encrypted_content"
        ));
        assert_eq!(history_rejected_count(&poisoned), 1);
        assert!(!is_history_rejected("The agent failed to complete the turn."));

        let again = vec![
            entry(MessageRole::Assistant, vec![error(
                "Grok: Please start a new session.",
            )]),
            entry(MessageRole::User, vec![]),
            entry(MessageRole::Assistant, vec![error(
                "Grok: Please start a new session.",
            )]),
            entry(MessageRole::Assistant, vec![]),
            entry(MessageRole::User, vec![]),
            entry(MessageRole::Assistant, vec![error(
                "Grok: encrypted_content mismatch. Please start a new session.",
            )]),
        ];
        assert_eq!(history_rejected_count(&again), 1);
        assert_eq!(
            compact_reason(HarnessId::Grok, "/nowhere", "s1", &again),
            Some(CompactReason::HistoryRejected)
        );

        let home = tempfile::tempdir().unwrap();
        let dir = grok_session_dir(home.path(), "/a b/c.d", "s1");
        assert!(dir.ends_with("sessions/%2Fa%20b%2Fc.d/s1"));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("chat_history.jsonl"), vec![0u8; 10]).unwrap();
        std::fs::write(dir.join("sub/x"), vec![0u8; 5]).unwrap();
        assert_eq!(dir_bytes(&dir), 15);
    }

    #[test]
    fn compacted_prompt_carries_summary_then_prompt() {
        let out = compacted_prompt(
            Some((3, "[{\"role\":\"user\",\"text\":\"hi\"}]".into())),
            "do X",
        );
        assert!(out.starts_with("Your context was compacted"));
        assert!(out.contains("MEMORY.md"));
        assert!(out.contains("(3 earlier messages omitted.)"));
        assert!(
            out.contains("<conversation>\n[{\"role\":\"user\",\"text\":\"hi\"}]\n</conversation>")
        );
        assert!(out.ends_with("\n\ndo X"));
    }
}
