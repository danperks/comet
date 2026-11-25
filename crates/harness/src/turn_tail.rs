//! A Cursor turn that "finished" on a provider error.
//!
//! When the model connection dies under a turn and Cursor's agent runtime
//! cannot bring it back, it writes the failure into the reply as ONE text
//! delta — `\n\nError: RetriableError: [canceled] http/2 stream closed with
//! error code CANCEL (0x8)` — and settles the turn as finished: the SDK's
//! run ends `finished` with no error, and `cursor-agent acp` answers the
//! `session/prompt` with `stopReason: end_turn` (chats b1b440a9, 2e8aee9a,
//! b3564a4f — all over the CLI; each right after a tool call started, with
//! the tool's result never arriving). Neither wire carries a structured
//! signal for it, so the shape IS the signal: the turn's final words, as
//! the runtime wrote them, are nothing but that error line (plus at most a
//! stack trace). Prose that quotes the same line streams token by token and
//! is followed by more text, a tool or reasoning, so it never qualifies; an
//! error the runtime retried past is followed by the retry's output and is
//! forgotten at the next boundary.
//!
//! Both Cursor drivers ([`crate::cursor`] over the SDK shim and
//! [`crate::acp`] over `cursor-agent`) feed their mapped events through a
//! [`TurnTail`] and consult it when a turn settles completed without an
//! error. Whether the error is worth a retry is
//! [`crate::transient_provider_error`]'s call.
//!
//! `cursor-agent` ends a turn its backend refused the same way, with one of
//! four `ActionRequiredError` lines and no `Error: ` prefix: `\n\nPlease
//! sign in to continue` when the auth token expired under the turn (chat
//! 995144ab: eleven minutes and forty tool calls in, and "Continue" went
//! straight through on the same session). That line after the turn had
//! done something is a token that lapsed, worth one retry; as the turn's
//! only output it is a signed-out account, and so is the retry's when the
//! account really is signed out. The other three are never a retry's to fix.

use zeron_proto::AgentEvent;

/// The turn's last top-level text delta, kept to tell a run that failed
/// from one that finished.
#[derive(Default)]
pub(crate) struct TurnTail {
    last_text: Option<String>,
    /// Whether the turn did anything before `last_text`: reasoning, a tool,
    /// a subagent or earlier text.
    had_progress: bool,
}

impl TurnTail {
    /// Note one mapped event of the turn. Subagent traffic is its own
    /// transcript, not this turn's reply.
    pub(crate) fn observe(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::TextDelta { text } => {
                self.had_progress |= self.last_text.is_some();
                self.last_text = Some(text.clone());
            }
            // A tool or reasoning closes the message being written.
            AgentEvent::ReasoningDelta { .. }
            | AgentEvent::ToolCall { .. }
            | AgentEvent::ToolResult { .. } => {
                self.last_text = None;
                self.had_progress = true;
            }
            // So does a consumed steer or a new session, and what follows
            // starts from nothing.
            AgentEvent::Steered { .. } | AgentEvent::SessionStarted { .. } => {
                self.last_text = None;
                self.had_progress = false;
            }
            AgentEvent::Subagent { .. } => self.had_progress = true,
            _ => {}
        }
    }

    /// The provider error the turn ended on, without its `Error: ` prefix.
    pub(crate) fn failure(&self) -> Option<String> {
        let text = self.last_text.as_deref()?;
        match action_required_line(text) {
            Some(SIGN_IN_LINE) if self.had_progress => Some(AUTH_EXPIRED_MID_TURN.to_owned()),
            Some(line) => Some(line.to_owned()),
            None => terminal_provider_error(text),
        }
    }

    /// Nothing carries across a turn.
    pub(crate) fn reset(&mut self) {
        self.last_text = None;
        self.had_progress = false;
    }
}

/// `cursor-agent`'s `ActionRequiredError("login")`: the account is signed
/// out, or its token expired under the turn.
const SIGN_IN_LINE: &str = "Please sign in to continue";

/// The other `ActionRequiredError` messages (`upgrade`, `payment`,
/// `config`), written the same way.
const ACTION_REQUIRED_LINES: [&str; 4] = [
    SIGN_IN_LINE,
    "Upgrade your plan to continue",
    "Add a payment method to continue",
    "Check your settings to continue",
];

/// [`SIGN_IN_LINE`] under a turn that was already working, in words
/// [`crate::transient_provider_error`] retries (the line itself reads as
/// signed out, which it leaves alone).
const AUTH_EXPIRED_MID_TURN: &str = "RetriableError: cursor-agent auth expired mid-turn";

/// `text` as one of `cursor-agent`'s `ActionRequiredError` lines and nothing
/// else.
fn action_required_line(text: &str) -> Option<&'static str> {
    let text = text.trim();
    ACTION_REQUIRED_LINES.into_iter().find(|line| *line == text)
}

/// The backend's generic failure line, written the same way.
pub(crate) const SERVER_ERROR_LINE: &str =
    "Something went wrong communicating with the server. Please try again.";

/// `text` as the runtime's terminal error block (see [`TurnTail`]): only
/// `Error: <Kind>Error: <message>` lines — `RetriableError`, `ConnectError`,
/// `NonRetriableError`, … — or the backend's generic line, each optionally
/// followed by stack-trace lines. The last such error, `Error: ` stripped.
pub(crate) fn terminal_provider_error(text: &str) -> Option<String> {
    let mut error: Option<String> = None;
    for line in text.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("Error: ")
            && is_error_kind_line(rest)
        {
            error = Some(rest.to_owned());
        } else if line == SERVER_ERROR_LINE {
            error = Some(line.to_owned());
        } else if error.is_some()
            && line.starts_with(char::is_whitespace)
            && line.trim_start().starts_with("at ")
        {
            continue;
        } else {
            return None;
        }
    }
    error
}

/// `<Kind>Error: <message>` — the SDK error classes stringify this way.
fn is_error_kind_line(rest: &str) -> bool {
    let Some((kind, message)) = rest.split_once(": ") else {
        return false;
    };
    kind.ends_with("Error")
        && kind.chars().all(|c| c.is_ascii_alphanumeric())
        && !message.trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeron_proto::{DoneStatus, HarnessId, ToolCall};

    const DROPPED: &str =
        "Error: RetriableError: [canceled] http/2 stream closed with error code CANCEL (0x8)";

    fn text(text: &str) -> AgentEvent {
        AgentEvent::TextDelta { text: text.into() }
    }

    #[test]
    fn transient_terminal_error_text_is_recognised() {
        // The delta the runtime wrote in chats b1b440a9 / 2e8aee9a / b3564a4f.
        assert_eq!(
            terminal_provider_error(&format!("\n\n{DROPPED}")).as_deref(),
            Some(&DROPPED["Error: ".len()..])
        );
        assert_eq!(
            terminal_provider_error("Error: RetriableError: [unavailable] PING timed out\n    at Object.next (file:///x.js:1:2)\n    at process.processTicksAndRejections (node:internal/process/task_queues:95:5)\n").as_deref(),
            Some("RetriableError: [unavailable] PING timed out")
        );
        assert_eq!(
            terminal_provider_error("Error: ConnectError: [unavailable] upstream connect error")
                .as_deref(),
            Some("ConnectError: [unavailable] upstream connect error")
        );
        assert_eq!(
            terminal_provider_error(SERVER_ERROR_LINE).as_deref(),
            Some(SERVER_ERROR_LINE)
        );
        // Permanent failures are still failures here; `transient_provider_error`
        // keeps them from being resumed.
        let permanent = terminal_provider_error(
            "Error: NonRetriableError: [unauthenticated] Invalid User API Key",
        )
        .unwrap();
        assert_eq!(crate::transient_provider_error(&permanent), None);
        assert_eq!(
            crate::transient_provider_error(&terminal_provider_error(DROPPED).unwrap()),
            Some("retriable")
        );
    }

    #[test]
    fn transient_terminal_error_needs_the_runtimes_shape() {
        for text in [
            "",
            "\n\n",
            "all done",
            // Prose around the line is an answer that quotes it.
            &format!("The turn died with:\n\n{DROPPED}\n\nRetrying now."),
            &format!("I saw `{DROPPED}` in the log."),
            &format!("{DROPPED}\nso I gave up"),
            // Not the SDK's error classes.
            "Error: something went wrong",
            "Error: 500",
            "error: RetriableError: lower case prefix",
            "Error: Retriable Error: spaced kind",
            "Error: RetriableError:",
            // A stack trace needs an error above it.
            "    at Object.next (file:///x.js:1:2)",
        ] {
            assert_eq!(terminal_provider_error(text), None, "{text:?}");
        }
    }

    #[test]
    fn transient_turn_tail_keeps_only_the_last_top_level_text() {
        let mut tail = TurnTail::default();
        tail.observe(&AgentEvent::SessionStarted {
            harness: HarnessId::Cursor,
            model: "auto".into(),
            tools: Vec::new(),
            cwd: "/tmp".into(),
            session_id: "a".into(),
            assistant_message_id: "m".into(),
        });
        tail.observe(&text("Now check the tests."));
        tail.observe(&AgentEvent::ToolCall {
            id: "c1".into(),
            call: ToolCall::Exec {
                command: "cargo test".into(),
            },
        });
        tail.observe(&text(&format!("\n\n{DROPPED}")));
        assert_eq!(
            tail.failure().as_deref(),
            Some(&DROPPED["Error: ".len()..]),
            "the error as the turn's last words"
        );
        // A subagent's words are not this turn's reply.
        tail.observe(&AgentEvent::Subagent {
            parent_tool_use_id: "task1".into(),
            event: Box::new(text("sub says hi")),
        });
        tail.observe(&AgentEvent::Subagent {
            parent_tool_use_id: "task1".into(),
            event: Box::new(AgentEvent::Done {
                status: DoneStatus::Completed,
                result: None,
                error: None,
                session_id: None,
            }),
        });
        // Token counts stream alongside the message.
        tail.observe(&AgentEvent::Usage {
            input_tokens: 1,
            output_tokens: 1,
        });
        assert!(tail.failure().is_some());
        // The runtime retried past it: the retry's reasoning closes the message.
        tail.observe(&AgentEvent::ReasoningDelta {
            text: "The tool is still running".into(),
        });
        assert_eq!(tail.failure(), None);
        // The same text streamed token by token, as a model quoting it would.
        tail.observe(&text("Error: RetriableError: [canceled] http/2 stream"));
        tail.observe(&text(" closed with error code CANCEL (0x8)"));
        assert_eq!(tail.failure(), None);
        // A consumed steer starts a new message.
        tail.observe(&text(&format!("\n\n{DROPPED}")));
        tail.observe(&AgentEvent::Steered {
            assistant_message_id: None,
            next_assistant_message_id: None,
        });
        assert_eq!(tail.failure(), None);
        // Nothing carries across a turn.
        tail.observe(&text(&format!("\n\n{DROPPED}")));
        tail.reset();
        assert_eq!(tail.failure(), None);
    }

    /// The chunk `cursor-agent` wrote in chat 995144ab.
    const SIGN_IN: &str = "\n\nPlease sign in to continue";

    fn session_started() -> AgentEvent {
        AgentEvent::SessionStarted {
            harness: HarnessId::Cursor,
            model: "auto".into(),
            tools: Vec::new(),
            cwd: "/tmp".into(),
            session_id: "a".into(),
            assistant_message_id: "m".into(),
        }
    }

    fn tool_call() -> AgentEvent {
        AgentEvent::ToolCall {
            id: "c1".into(),
            call: ToolCall::Exec {
                command: "cargo test".into(),
            },
        }
    }

    fn tool_result() -> AgentEvent {
        AgentEvent::ToolResult {
            id: "c1".into(),
            is_error: false,
            output: None,
            diff: None,
            preview_paths: Vec::new(),
            image_payloads: Vec::new(),
            exit_code: None,
        }
    }

    fn reasoning() -> AgentEvent {
        AgentEvent::ReasoningDelta {
            text: "Run the tests next.".into(),
        }
    }

    #[test]
    fn transient_sign_in_under_a_working_turn_is_worth_a_retry() {
        for (what, progress) in [
            ("a tool", vec![tool_call(), tool_result()]),
            ("a tool still running", vec![tool_call()]),
            ("reasoning", vec![reasoning()]),
            ("earlier text", vec![text("Now check the tests.")]),
            (
                "a subagent",
                vec![AgentEvent::Subagent {
                    parent_tool_use_id: "task1".into(),
                    event: Box::new(text("sub says hi")),
                }],
            ),
        ] {
            let mut tail = TurnTail::default();
            tail.observe(&session_started());
            for event in &progress {
                tail.observe(event);
            }
            tail.observe(&text(SIGN_IN));
            let failure = tail.failure();
            assert_eq!(failure.as_deref(), Some(AUTH_EXPIRED_MID_TURN), "{what}");
            assert_eq!(
                crate::transient_provider_error(&failure.unwrap()),
                Some("retriable"),
                "{what}"
            );
        }
    }

    #[test]
    fn transient_sign_in_as_a_turns_only_output_is_signed_out() {
        let progress = [tool_call(), tool_result(), reasoning(), text("partial")];
        let steered = AgentEvent::Steered {
            assistant_message_id: None,
            next_assistant_message_id: None,
        };
        let fresh = TurnTail::default();
        let mut new_session = TurnTail::default();
        let mut after_steer = TurnTail::default();
        let mut next_turn = TurnTail::default();
        for event in &progress {
            new_session.observe(event);
            after_steer.observe(event);
            next_turn.observe(event);
        }
        new_session.observe(&session_started());
        after_steer.observe(&steered);
        next_turn.reset();
        for (what, mut tail) in [
            ("nothing before it", fresh),
            ("a new session", new_session),
            ("a consumed steer", after_steer),
            ("the next turn", next_turn),
        ] {
            // Token counts are not the turn working.
            tail.observe(&AgentEvent::Usage {
                input_tokens: 1,
                output_tokens: 1,
            });
            tail.observe(&text(SIGN_IN));
            let failure = tail.failure();
            assert_eq!(failure.as_deref(), Some(SIGN_IN_LINE), "{what}");
            assert_eq!(
                crate::transient_provider_error(&failure.unwrap()),
                None,
                "{what}"
            );
        }
    }

    #[test]
    fn transient_other_action_required_lines_are_never_retried() {
        for line in &ACTION_REQUIRED_LINES[1..] {
            let mut tail = TurnTail::default();
            tail.observe(&text(&format!("\n\n{line}")));
            assert_eq!(tail.failure().as_deref(), Some(*line), "cold");
            // The same after the turn had worked.
            tail.observe(&tool_call());
            tail.observe(&tool_result());
            tail.observe(&reasoning());
            tail.observe(&text("Now check the tests."));
            tail.observe(&text(&format!("\n\n{line}")));
            let failure = tail.failure();
            assert_eq!(failure.as_deref(), Some(*line), "mid-turn");
            assert_eq!(
                crate::transient_provider_error(&failure.unwrap()),
                None,
                "{line}"
            );
        }
    }

    #[test]
    fn transient_action_required_line_needs_the_runtimes_shape() {
        for line in ACTION_REQUIRED_LINES {
            for quoted in [
                format!("The agent said:\n\n{line}"),
                format!("I saw \"{line}\" in the log."),
                format!("{line}\nso I gave up"),
                format!("{line}."),
                format!("Error: {line}"),
                line.to_lowercase(),
            ] {
                let mut tail = TurnTail::default();
                tail.observe(&tool_call());
                tail.observe(&text(&quoted));
                assert_eq!(tail.failure(), None, "{quoted:?}");
            }
            // Streamed token by token, as a model quoting it would.
            let (head, rest) = line.split_at(line.len() / 2);
            let mut tail = TurnTail::default();
            tail.observe(&tool_call());
            tail.observe(&text(head));
            tail.observe(&text(rest));
            assert_eq!(tail.failure(), None, "{line:?} in two chunks");
            // Followed by more work, the runtime got past it.
            tail.observe(&text(&format!("\n\n{line}")));
            assert!(tail.failure().is_some());
            tail.observe(&reasoning());
            assert_eq!(tail.failure(), None, "{line:?} then reasoning");
        }
    }
}
