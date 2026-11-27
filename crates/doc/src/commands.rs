//! Durable command ledger — port of `packages/session-doc/src/commands.ts`.
//!
//! Rules (verbatim from zeron's design):
//! 1. Each device inserts only its own entries; entries are append-only and immutable.
//! 2. The chat's HOST is the sole writer of command outcomes; a composer may only set
//!    `cancelled` on its own still-pending entries.
//! 3. Evaluation (`evaluate_command`, pure): processed-id dedupe → Skip; expired TTL → Expired;
//!    a newer interrupt supersedes an older interrupt; user prompts never supersede each other; an interrupt whose
//!    `based_on.turn_id` is already past → Superseded; otherwise Execute.

use serde::{Deserialize, Serialize};

use zeron_proto::{RunRequest, UserInputAnswer};

use crate::constants::COMMAND_DEFAULT_TTL_MS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SessionCommandKind {
    Run,
    Steer,
    Interrupt,
    RespondInput,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SessionCommandStatus {
    Pending,
    Applied,
    Rejected,
    Expired,
    Superseded,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum SessionCommandPayload {
    #[serde(rename_all = "camelCase")]
    Run {
        request: RunRequest,
        /// Client-minted message id for the optimistic user entry (dedup key).
        message_id: String,
    },
    #[serde(rename_all = "camelCase")]
    Steer {
        prompt: String,
        message_id: Option<String>,
        /// Stop the turn in flight and start a new one with this prompt at
        /// once, rather than wait for the agent to read it (an agent's
        /// message to a busy chat). Absent on the wire when false, so a host
        /// that predates it reads an ordinary steer.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        interrupt: bool,
    },
    Interrupt {},
    #[serde(rename_all = "camelCase")]
    RespondInput {
        request_id: String,
        answers: Vec<UserInputAnswer>,
    },
}

impl SessionCommandPayload {
    pub fn kind(&self) -> SessionCommandKind {
        match self {
            SessionCommandPayload::Run { .. } => SessionCommandKind::Run,
            SessionCommandPayload::Steer { .. } => SessionCommandKind::Steer,
            SessionCommandPayload::Interrupt {} => SessionCommandKind::Interrupt,
            SessionCommandPayload::RespondInput { .. } => SessionCommandKind::RespondInput,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandBasedOn {
    pub turn_id: Option<String>,
    pub frontier: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCommandEntry {
    pub id: String,
    pub payload: SessionCommandPayload,
    pub issued_by: String,
    /// Epoch millis.
    pub issued_at: i64,
    #[serde(default)]
    pub based_on: Option<CommandBasedOn>,
    /// Epoch millis; defaults to issued_at + COMMAND_DEFAULT_TTL_MS when absent.
    #[serde(default)]
    pub expires_at: Option<i64>,
    pub status: SessionCommandStatus,
    #[serde(default)]
    pub resolution: Option<String>,
}

impl SessionCommandEntry {
    pub fn kind(&self) -> SessionCommandKind {
        self.payload.kind()
    }

    pub fn effective_expiry(&self) -> i64 {
        self.expires_at
            .unwrap_or(self.issued_at + COMMAND_DEFAULT_TTL_MS)
    }
}

/// Rule 2: only the composer that issued a still-pending command may cancel it.
pub fn can_composer_cancel(entry: &SessionCommandEntry, device_id: &str) -> bool {
    entry.status == SessionCommandStatus::Pending && entry.issued_by == device_id
}

/// The newest prompt (a `Run` or `Steer` carrying a message id) when the host
/// refused it before its message reached the transcript (`landed` says which
/// message ids did): a chat whose turn never started, and why.
pub fn rejected_prompt(
    commands: &[SessionCommandEntry],
    landed: impl Fn(&str) -> bool,
) -> Option<&SessionCommandEntry> {
    let latest = commands.iter().rev().find_map(|cmd| match &cmd.payload {
        SessionCommandPayload::Run { message_id, .. } => Some((cmd, message_id.as_str())),
        SessionCommandPayload::Steer {
            message_id: Some(message_id),
            ..
        } => Some((cmd, message_id.as_str())),
        _ => None,
    });
    latest
        .filter(|(cmd, message_id)| {
            cmd.status == SessionCommandStatus::Rejected && !landed(message_id)
        })
        .map(|(cmd, _)| cmd)
}

/// A [`rejected_prompt`] as readers of a transcript window see it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RejectedCommand {
    pub id: String,
    pub kind: SessionCommandKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl From<&SessionCommandEntry> for RejectedCommand {
    fn from(cmd: &SessionCommandEntry) -> Self {
        Self {
            id: cmd.id.clone(),
            kind: cmd.kind(),
            error: cmd.resolution.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandDisposition {
    /// Already in the processed ledger — do nothing (idempotence).
    Skip,
    /// Mark expired.
    Expired,
    /// Mark superseded.
    Superseded,
    /// Mark processed BEFORE executing, then execute.
    Execute,
}

/// Context the host evaluates a pending command against.
pub struct EvaluationContext<'a> {
    /// Processed-command ledger membership test.
    pub is_processed: &'a dyn Fn(&str) -> bool,
    /// Current wall clock, epoch millis.
    pub now_ms: i64,
    /// All command entries in doc order (used to find newer same-kind entries).
    pub entries: &'a [SessionCommandEntry],
    /// The id of the turn currently (or most recently) running, if any.
    pub current_turn_id: Option<&'a str>,
    /// True when the given turn id has already completed.
    pub turn_is_past: &'a dyn Fn(&str) -> bool,
}

/// Rule 3 — pure evaluation of a single pending command.
pub fn evaluate_command(
    entry: &SessionCommandEntry,
    cx: &EvaluationContext<'_>,
) -> CommandDisposition {
    if (cx.is_processed)(&entry.id) {
        return CommandDisposition::Skip;
    }
    if cx.now_ms >= entry.effective_expiry() {
        return CommandDisposition::Expired;
    }
    // Interrupts are redundant control signals; steers are distinct user messages.
    // Coalescing steers loses prompts when remote sync delivers a batch.
    let kind = entry.kind();
    if kind == SessionCommandKind::Interrupt {
        let has_newer_same_kind = cx.entries.iter().any(|other| {
            other.id != entry.id
                && other.kind() == kind
                && other.status == SessionCommandStatus::Pending
                && other.issued_at > entry.issued_at
        });
        if has_newer_same_kind {
            return CommandDisposition::Superseded;
        }
    }
    // An interrupt aimed at a turn that already finished is moot.
    if kind == SessionCommandKind::Interrupt
        && let Some(based_on) = &entry.based_on
        && let Some(turn_id) = &based_on.turn_id
    {
        let is_current = cx.current_turn_id == Some(turn_id.as_str());
        if !is_current && (cx.turn_is_past)(turn_id) {
            return CommandDisposition::Superseded;
        }
    }
    CommandDisposition::Execute
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, payload: SessionCommandPayload, issued_at: i64) -> SessionCommandEntry {
        SessionCommandEntry {
            id: id.into(),
            payload,
            issued_by: "device-a".into(),
            issued_at,
            based_on: None,
            expires_at: None,
            status: SessionCommandStatus::Pending,
            resolution: None,
        }
    }

    fn steer(id: &str, issued_at: i64) -> SessionCommandEntry {
        entry(
            id,
            SessionCommandPayload::Steer {
                prompt: "go".into(),
                message_id: None,
                interrupt: false,
            },
            issued_at,
        )
    }

    fn cx<'a>(
        entries: &'a [SessionCommandEntry],
        processed: &'a dyn Fn(&str) -> bool,
        turn_is_past: &'a dyn Fn(&str) -> bool,
        now_ms: i64,
        current_turn_id: Option<&'a str>,
    ) -> EvaluationContext<'a> {
        EvaluationContext {
            is_processed: processed,
            now_ms,
            entries,
            current_turn_id,
            turn_is_past,
        }
    }

    const NEVER: fn(&str) -> bool = |_| false;

    #[test]
    fn processed_commands_are_skipped() {
        let e = steer("c1", 1_000);
        let entries = vec![e.clone()];
        let processed = |id: &str| id == "c1";
        let cx = cx(&entries, &processed, &NEVER, 2_000, None);
        assert_eq!(evaluate_command(&e, &cx), CommandDisposition::Skip);
    }

    #[test]
    fn expired_commands_are_expired() {
        let e = steer("c1", 0);
        let entries = vec![e.clone()];
        let cx = cx(&entries, &NEVER, &NEVER, COMMAND_DEFAULT_TTL_MS + 1, None);
        assert_eq!(evaluate_command(&e, &cx), CommandDisposition::Expired);
    }

    #[test]
    fn newer_steer_preserves_older_pending_steer() {
        let older = steer("c1", 1_000);
        let newer = steer("c2", 2_000);
        let entries = vec![older.clone(), newer.clone()];
        let cx1 = cx(&entries, &NEVER, &NEVER, 3_000, None);
        assert_eq!(evaluate_command(&older, &cx1), CommandDisposition::Execute);
        assert_eq!(evaluate_command(&newer, &cx1), CommandDisposition::Execute);
    }

    #[test]
    fn batched_remote_steers_all_execute_once_even_with_clock_skew() {
        use std::collections::HashSet;
        for count in [2, 20, 200] {
            let entries: Vec<_> = (0..count)
                .map(|i| {
                    entry(
                        &format!("c{i}"),
                        SessionCommandPayload::Steer {
                            prompt: format!("unique message {i}"),
                            message_id: Some(format!("m{i}")),
                            interrupt: false,
                        },
                        1_000 + (i * 17 % 23),
                    )
                })
                .collect();
            let mut processed = HashSet::new();
            for _ in 0..3 {
                for entry in &entries {
                    let expected = if processed.contains(&entry.id) {
                        CommandDisposition::Skip
                    } else {
                        CommandDisposition::Execute
                    };
                    let seen = |id: &str| processed.contains(id);
                    let context = cx(&entries, &seen, &NEVER, 2_000, None);
                    assert_eq!(evaluate_command(entry, &context), expected);
                    processed.insert(entry.id.clone());
                }
            }
            assert_eq!(processed.len(), count as usize);
        }
    }

    /// The wire shape of a steer is unchanged unless it interrupts: an older
    /// host reads either as an ordinary steer, and an older sender's steer
    /// (no `interrupt`) reads as one that doesn't.
    #[test]
    fn an_interrupting_steer_only_adds_its_flag_to_the_wire() {
        let plain = SessionCommandPayload::Steer {
            prompt: "go".into(),
            message_id: Some("m1".into()),
            interrupt: false,
        };
        let wire = serde_json::json!({ "kind": "steer", "prompt": "go", "messageId": "m1" });
        assert_eq!(serde_json::to_value(&plain).unwrap(), wire);
        assert_eq!(
            serde_json::from_value::<SessionCommandPayload>(wire).unwrap(),
            plain
        );

        let urgent = SessionCommandPayload::Steer {
            prompt: "go".into(),
            message_id: Some("m1".into()),
            interrupt: true,
        };
        let wire = serde_json::to_value(&urgent).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({
                "kind": "steer", "prompt": "go", "messageId": "m1", "interrupt": true
            })
        );
        assert_eq!(
            serde_json::from_value::<SessionCommandPayload>(wire).unwrap(),
            urgent
        );
        assert_eq!(urgent.kind(), SessionCommandKind::Steer);
    }

    /// Interrupting steers are messages like any steer: each runs, and a
    /// newer one never supersedes an older one.
    #[test]
    fn interrupting_steers_are_not_superseded() {
        let urgent = |id: &str, issued_at| {
            entry(
                id,
                SessionCommandPayload::Steer {
                    prompt: format!("message {id}"),
                    message_id: Some(format!("m-{id}")),
                    interrupt: true,
                },
                issued_at,
            )
        };
        let entries = vec![urgent("c1", 1_000), urgent("c2", 2_000)];
        let context = cx(&entries, &NEVER, &NEVER, 3_000, Some("turn-1"));
        for entry in &entries {
            assert_eq!(evaluate_command(entry, &context), CommandDisposition::Execute);
        }
    }

    #[test]
    fn newer_interrupt_still_supersedes_older_interrupt() {
        let entries = vec![
            entry("i1", SessionCommandPayload::Interrupt {}, 1_000),
            entry("i2", SessionCommandPayload::Interrupt {}, 2_000),
        ];
        let context = cx(&entries, &NEVER, &NEVER, 3_000, None);
        assert_eq!(
            evaluate_command(&entries[0], &context),
            CommandDisposition::Superseded
        );
        assert_eq!(
            evaluate_command(&entries[1], &context),
            CommandDisposition::Execute
        );
    }

    #[test]
    fn interrupt_for_past_turn_is_superseded() {
        let mut e = entry("c1", SessionCommandPayload::Interrupt {}, 1_000);
        e.based_on = Some(CommandBasedOn {
            turn_id: Some("turn-1".into()),
            frontier: None,
        });
        let entries = vec![e.clone()];
        let past = |id: &str| id == "turn-1";
        let cx1 = cx(&entries, &NEVER, &past, 2_000, Some("turn-2"));
        assert_eq!(evaluate_command(&e, &cx1), CommandDisposition::Superseded);
        // …but if that turn is still the current one, execute.
        let cx2 = cx(&entries, &NEVER, &past, 2_000, Some("turn-1"));
        assert_eq!(evaluate_command(&e, &cx2), CommandDisposition::Execute);
    }

    #[test]
    fn runs_are_not_superseded_by_newer_runs() {
        // Two queued runs both execute (in order); supersession applies to interrupts only.
        let r1 = entry(
            "r1",
            SessionCommandPayload::Run {
                request: run_request(),
                message_id: "m1".into(),
            },
            1_000,
        );
        let r2 = entry(
            "r2",
            SessionCommandPayload::Run {
                request: run_request(),
                message_id: "m2".into(),
            },
            2_000,
        );
        let entries = vec![r1.clone(), r2.clone()];
        let cx1 = cx(&entries, &NEVER, &NEVER, 3_000, None);
        assert_eq!(evaluate_command(&r1, &cx1), CommandDisposition::Execute);
        assert_eq!(evaluate_command(&r2, &cx1), CommandDisposition::Execute);
    }

    #[test]
    fn composer_cancel_rules() {
        let e = steer("c1", 1_000);
        assert!(can_composer_cancel(&e, "device-a"));
        assert!(!can_composer_cancel(&e, "device-b"));
        let mut applied = e.clone();
        applied.status = SessionCommandStatus::Applied;
        assert!(!can_composer_cancel(&applied, "device-a"));
    }

    fn run_request() -> RunRequest {
        RunRequest {
            mcp: None,
            prompt: "hello".into(),
            harness: None,
            model: None,
            reasoning: None,
            model_options: Default::default(),
            cwd: "/tmp".into(),
            sandbox: zeron_proto::SandboxLevel::WorkspaceWrite,
            auto_approve: false,
            access: Default::default(),
            plan: false,
            code_mode: false,
            zeron_mcp_only: false,
            attachments: Vec::new(),
            worktree: None,
            resume: None,
            env: Default::default(),
            extra_mcp: Vec::new(),
        }
    }
}
