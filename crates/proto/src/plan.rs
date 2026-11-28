//! The agent's plan write-up, as tool calls carry it.
//!
//! Plans have no event of their own. Steps arrive as [`ToolCall::Todo`]; the
//! prose arrives one of two ways:
//!
//! - **A plan document**: a file whose name ends in `.plan.md` (Cursor's
//!   convention, e.g. `~/.cursor/plans/<slug>.plan.md`), written with the
//!   ordinary file tools. Read naively that is a file write like any other,
//!   which reads the plan being written as the plan being built.
//! - **A plan hand-off tool**: a call named like `ExitPlanMode` /
//!   `create_plan` whose input carries the markdown under `plan`.
//!
//! The doc's privacy policy strips tool inputs, so the write-up survives into
//! the transcript only through [`keep_plan_write`], which keeps exactly the
//! prose (capped at [`PLAN_CAP`]) and nothing else.

use crate::ToolCall;

/// Ceiling on a kept write-up. A plan is a page or two; this bounds what one
/// tool call can add to a synced doc.
pub const PLAN_CAP: usize = 16 * 1024;

/// How a tool call touched the agent's plan document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanWrite {
    /// A whole-file write: the plan being written (or rewritten).
    Created,
    /// A targeted edit or patch: a revision of a plan already on the
    /// transcript.
    Edited,
}

/// Whether a path is the agent's plan document rather than a file in the tree
/// it is planning changes to. Recognised by the doubled `.plan.md` extension,
/// deliberately not anchored to one harness's directory.
pub fn is_plan_document(path: &str) -> bool {
    path.rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .ends_with(".plan.md")
}

/// The plan document a tool call wrote, or `None` when it left the plan
/// alone. A patch with no path names no file, so it stays an ordinary write.
pub fn plan_document_write(call: &ToolCall) -> Option<PlanWrite> {
    match call {
        ToolCall::WriteFile { path, .. } if is_plan_document(path) => Some(PlanWrite::Created),
        ToolCall::EditFile { path, .. } if is_plan_document(path) => Some(PlanWrite::Edited),
        ToolCall::ApplyPatch { path: Some(path) } if is_plan_document(path) => {
            Some(PlanWrite::Edited)
        }
        _ => None,
    }
}

/// The markdown write-up a tool call carries, if it carries one: a plan
/// document's full content, or a hand-off tool's `plan` input. Blank prose is
/// no prose.
pub fn plan_markdown(call: &ToolCall) -> Option<&str> {
    let text = match call {
        ToolCall::WriteFile {
            path,
            content: Some(content),
        } if is_plan_document(path) => content.as_str(),
        ToolCall::Unknown {
            name,
            input: Some(input),
        }
        | ToolCall::Mcp {
            tool: name,
            input: Some(input),
            ..
        } if is_plan_tool(name) => input.get("plan")?.as_str()?,
        _ => return None,
    };
    let text = text.trim();
    (!text.is_empty()).then_some(text)
}

/// A hand-off tool by name: `ExitPlanMode`, `exit_plan_mode`, `create_plan`…
fn is_plan_tool(name: &str) -> bool {
    name.to_ascii_lowercase().contains("plan")
}

/// The doc-safe form of a call that carries a write-up: the path or tool name
/// plus the prose (capped), every other input dropped. `None` for any other
/// call, which the doc's ordinary privacy policy handles. Idempotent.
pub fn keep_plan_write(call: &ToolCall) -> Option<ToolCall> {
    let plan = cap(plan_markdown(call)?);
    Some(match call {
        ToolCall::WriteFile { path, .. } => ToolCall::WriteFile {
            path: path.clone(),
            content: Some(plan),
        },
        ToolCall::Mcp { server, tool, .. } => ToolCall::Mcp {
            server: server.clone(),
            tool: tool.clone(),
            input: Some(serde_json::json!({ "plan": plan })),
        },
        ToolCall::Unknown { name, .. } => ToolCall::Unknown {
            name: name.clone(),
            input: Some(serde_json::json!({ "plan": plan })),
        },
        _ => return None,
    })
}

fn cap(text: &str) -> String {
    if text.len() <= PLAN_CAP {
        return text.to_owned();
    }
    let mut end = PLAN_CAP;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_documents_are_recognised_by_their_double_extension() {
        assert!(is_plan_document(
            "/Users/x/.cursor/plans/fix-auth-4f2a.plan.md"
        ));
        assert!(is_plan_document("notes.plan.md"));
        assert!(is_plan_document("C:\\plans\\a.plan.md"));
        assert!(!is_plan_document("README.md"));
        assert!(
            !is_plan_document("docs/plan.md"),
            "a file named plan is not one"
        );
        assert!(!is_plan_document("plans/.plan.md.bak"));
    }

    #[test]
    fn writes_edits_and_patches_to_the_plan_are_classified() {
        let write = ToolCall::WriteFile {
            path: "a.plan.md".into(),
            content: None,
        };
        assert_eq!(plan_document_write(&write), Some(PlanWrite::Created));
        let edit = ToolCall::EditFile {
            path: "a.plan.md".into(),
            old_string: None,
            new_string: None,
        };
        assert_eq!(plan_document_write(&edit), Some(PlanWrite::Edited));
        assert_eq!(
            plan_document_write(&ToolCall::ApplyPatch {
                path: Some("a.plan.md".into())
            }),
            Some(PlanWrite::Edited)
        );
        assert_eq!(
            plan_document_write(&ToolCall::ApplyPatch { path: None }),
            None
        );
        let source = ToolCall::WriteFile {
            path: "src/main.rs".into(),
            content: None,
        };
        assert_eq!(plan_document_write(&source), None);
    }

    #[test]
    fn a_write_up_rides_a_plan_document_or_a_hand_off_tool() {
        let doc = ToolCall::WriteFile {
            path: "p.plan.md".into(),
            content: Some("  # Plan\n\nSteps.  ".into()),
        };
        assert_eq!(plan_markdown(&doc), Some("# Plan\n\nSteps."));
        let exit = ToolCall::Unknown {
            name: "ExitPlanMode".into(),
            input: Some(serde_json::json!({ "plan": "# Do it", "other": "secret" })),
        };
        assert_eq!(plan_markdown(&exit), Some("# Do it"));

        let source = ToolCall::WriteFile {
            path: "src/main.rs".into(),
            content: Some("fn main() {}".into()),
        };
        assert_eq!(plan_markdown(&source), None, "only plan documents");
        let unrelated = ToolCall::Unknown {
            name: "Bash".into(),
            input: Some(serde_json::json!({ "plan": "not a plan tool" })),
        };
        assert_eq!(plan_markdown(&unrelated), None);
        let blank = ToolCall::Unknown {
            name: "ExitPlanMode".into(),
            input: Some(serde_json::json!({ "plan": "   " })),
        };
        assert_eq!(plan_markdown(&blank), None);
    }

    #[test]
    fn kept_calls_carry_only_the_capped_prose_and_are_idempotent() {
        let exit = ToolCall::Unknown {
            name: "ExitPlanMode".into(),
            input: Some(serde_json::json!({ "plan": "# Do it", "secret": "x" })),
        };
        let kept = keep_plan_write(&exit).expect("a plan call");
        assert_eq!(
            kept,
            ToolCall::Unknown {
                name: "ExitPlanMode".into(),
                input: Some(serde_json::json!({ "plan": "# Do it" })),
            }
        );
        assert_eq!(keep_plan_write(&kept), Some(kept.clone()));

        let long = ToolCall::WriteFile {
            path: "p.plan.md".into(),
            content: Some("é".repeat(PLAN_CAP)),
        };
        let ToolCall::WriteFile {
            content: Some(content),
            ..
        } = keep_plan_write(&long).expect("a plan document")
        else {
            panic!("still a write");
        };
        assert!(content.len() <= PLAN_CAP);
        assert!(
            keep_plan_write(&ToolCall::Exec {
                command: "ls".into()
            })
            .is_none()
        );
    }
}
