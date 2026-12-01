//! Plan state derived from a session transcript.

use zeron_proto::ToolCall;
use zeron_proto::plan::{plan_document_write, plan_markdown};

use crate::{MessagePart, SessionMessageEntry};

/// Whether a written plan is still waiting for the user to build it.
///
/// Walks newest-first and answers on whichever comes first: a write to the
/// tree means the plan has been acted on (false); a plan write-up — a plan
/// document write, or a hand-off tool carrying prose — means it has not
/// (true). User turns are walked straight past: asking about a plan is not
/// building it.
///
/// Commands deliberately do not count (plan mode runs read-only commands
/// throughout), and a bare checklist is not a plan awaiting build — Build
/// reads the write-up, and there is none to read. A write to the plan document
/// itself is the one write that means the opposite of the rest: plan modes
/// revise the write-up with the ordinary file tools.
pub fn plan_awaiting_build(transcript: &[SessionMessageEntry]) -> bool {
    for part in transcript
        .iter()
        .rev()
        .flat_map(|entry| entry.parts.iter().rev())
    {
        let MessagePart::Tool { call, .. } = part else {
            continue;
        };
        if plan_document_write(call).is_some() || plan_markdown(call).is_some() {
            return true;
        }
        if matches!(
            call,
            ToolCall::WriteFile { .. } | ToolCall::EditFile { .. } | ToolCall::ApplyPatch { .. }
        ) {
            return false;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use zeron_proto::{LIVE_PLAN_TOOL_ID, TodoItem, TodoStatus};

    use super::*;
    use crate::MessageRole;

    fn tool(call: ToolCall) -> MessagePart {
        MessagePart::Tool {
            id: LIVE_PLAN_TOOL_ID.into(),
            call,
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

    fn entry(role: MessageRole, parts: Vec<MessagePart>) -> SessionMessageEntry {
        SessionMessageEntry {
            id: "m".into(),
            role,
            parts,
            created_at: 0,
            device_id: "d".into(),
            status: None,
            continuation_of: None,
            duration_ms: None,
        }
    }

    fn assistant(parts: Vec<MessagePart>) -> SessionMessageEntry {
        entry(MessageRole::Assistant, parts)
    }

    fn user(text: &str) -> SessionMessageEntry {
        entry(
            MessageRole::User,
            vec![MessagePart::Text {
                id: "t".into(),
                text: text.into(),
            }],
        )
    }

    fn plan() -> MessagePart {
        tool(ToolCall::WriteFile {
            path: "/Users/x/.cursor/plans/build-it.plan.md".into(),
            content: Some("# Build it\n\nDetails.".into()),
        })
    }

    fn edit(path: &str) -> MessagePart {
        tool(ToolCall::EditFile {
            path: path.into(),
            old_string: None,
            new_string: None,
        })
    }

    fn todos() -> MessagePart {
        tool(ToolCall::Todo {
            items: vec![TodoItem::new("build it", TodoStatus::Pending)],
        })
    }

    #[test]
    fn written_plan_waits_for_build() {
        assert!(plan_awaiting_build(&[assistant(vec![plan()])]));
        let handoff = tool(ToolCall::Unknown {
            name: "ExitPlanMode".into(),
            input: Some(serde_json::json!({ "plan": "# Do it" })),
        });
        assert!(plan_awaiting_build(&[assistant(vec![handoff])]));
    }

    #[test]
    fn tree_write_retires_the_pending_plan() {
        assert!(!plan_awaiting_build(&[
            assistant(vec![plan()]),
            user("go ahead"),
            assistant(vec![edit("src/main.rs")]),
        ]));
        // The same turn: a plan followed by an edit is already under way…
        assert!(!plan_awaiting_build(&[assistant(vec![
            plan(),
            edit("src/main.rs")
        ])]));
        // …and an edit followed by a plan is a plan for the rest.
        assert!(plan_awaiting_build(&[assistant(vec![
            edit("src/main.rs"),
            plan()
        ])]));
    }

    /// Asking about the plan is not building it, and neither is running
    /// read-only commands.
    #[test]
    fn talking_and_commands_do_not_retire_it() {
        assert!(plan_awaiting_build(&[
            assistant(vec![plan()]),
            user("did you make the PR?"),
            assistant(vec![tool(ToolCall::Exec {
                command: "git status".into()
            })]),
        ]));
    }

    /// Plan modes revise the write-up with ordinary file tools, so the turn
    /// that hands the plan over often ends on an edit — of the plan itself.
    #[test]
    fn revising_the_plan_document_leaves_it_awaiting_build() {
        assert!(plan_awaiting_build(&[assistant(vec![
            plan(),
            edit("/Users/x/.cursor/plans/build-it.plan.md"),
        ])]));
    }

    #[test]
    fn a_checklist_without_prose_is_not_awaiting_build() {
        assert!(!plan_awaiting_build(&[
            user("go"),
            assistant(vec![todos()])
        ]));
        assert!(!plan_awaiting_build(&[]));
    }
}
