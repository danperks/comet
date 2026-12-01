//! The agent's plan for viewer devices, over a session snapshot: the
//! desktop Plan tab's write-up and Build (`crates/ui/src/plan.rs`,
//! `pickers/plan_mode.rs`, `composer/plan_build.rs`), plus the checklist the
//! desktop keeps in its Todo panel.
//!
//! Plans have no doc type of their own. The steps are the freshest
//! [`ToolCall::Todo`] in the transcript and the prose is the freshest
//! write-up a tool carried ([`zeron_proto::plan`]: a `.plan.md` document write
//! or an `ExitPlanMode`-style hand-off); the two don't arrive together, so
//! [`latest_plan`] gathers them field by field. "Where are we" follows the
//! step the agent marked in progress ([`next_step`]), else the first unfinished step.

use std::sync::Arc;

use zeron_proto::plan::{plan_document_write, plan_markdown};
use zeron_proto::{ChatConfig, ChatIndicator, TodoItem, TodoStatus, ToolCall};

use crate::error::Result;
use crate::session::{Entry, SessionHandle, SessionSnapshot};
use crate::{Client, MessagePart, SendRequest};

/// The freshest write-up and the freshest checklist in a transcript.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    pub markdown: Option<String>,
    /// Newest revision; empty for a prose-only plan.
    pub steps: Vec<TodoItem>,
}

/// The current plan in `transcript`, or `None` when the agent never wrote one.
/// Scanned newest-first, stopping once both halves are in hand. Empty lists
/// are skipped: an emptied checklist must not blank a plan an earlier one
/// filled.
pub fn latest_plan(transcript: &[Arc<Entry>]) -> Option<Plan> {
    let mut found = Plan::default();
    for entry in transcript.iter().rev() {
        for part in entry.parts().iter().rev() {
            let MessagePart::Tool { call, .. } = part else {
                continue;
            };
            match call {
                ToolCall::Todo { items } if found.steps.is_empty() && !items.is_empty() => {
                    found.steps = items.clone();
                }
                call if found.markdown.is_none() => {
                    found.markdown = plan_markdown(call).map(str::to_owned);
                }
                _ => {}
            }
            if found.markdown.is_some() && !found.steps.is_empty() {
                return Some(found);
            }
        }
    }
    (found.markdown.is_some() || !found.steps.is_empty()).then_some(found)
}

pub fn done_count(items: &[TodoItem]) -> usize {
    items.iter().filter(|item| item.done).count()
}

/// The step the run is on: the one marked in progress, else the first
/// unfinished one; `None` once every step is done.
pub fn next_step(items: &[TodoItem]) -> Option<usize> {
    items
        .iter()
        .position(|item| item.status() == TodoStatus::InProgress)
        .or_else(|| items.iter().position(|item| !item.done))
}

/// A plan nobody has started says how big it is rather than "0 of 5 done".
pub fn progress_label(items: &[TodoItem]) -> String {
    let done = done_count(items);
    let total = items.len();
    match done {
        0 => format!("{total} step{}", if total == 1 { "" } else { "s" }),
        _ if done == total => "All steps done".to_string(),
        _ => format!("{done} of {total} done"),
    }
}

/// Progress at a glance once there are steps.
pub fn title(plan: Option<&Plan>) -> String {
    match plan {
        Some(plan) if !plan.steps.is_empty() => {
            format!("Plan {}/{}", done_count(&plan.steps), plan.steps.len())
        }
        _ => "Plan".into(),
    }
}

/// [`zeron_doc::plan::plan_awaiting_build`] without copying the transcript:
/// the newest entry that decides (a plan write-up or a write to the tree)
/// is the one the shared predicate reads.
pub fn awaiting_build(transcript: &[Arc<Entry>]) -> bool {
    let decides = |part: &MessagePart| match part {
        MessagePart::Tool { call, .. } => {
            plan_document_write(call).is_some()
                || plan_markdown(call).is_some()
                || matches!(
                    call,
                    ToolCall::WriteFile { .. }
                        | ToolCall::EditFile { .. }
                        | ToolCall::ApplyPatch { .. }
                )
        }
        _ => false,
    };
    transcript
        .iter()
        .rev()
        .find(|entry| entry.parts().iter().any(decides))
        .is_some_and(|entry| {
            zeron_doc::plan::plan_awaiting_build(std::slice::from_ref(&*entry.message))
        })
}

const BUILD_INTRO: &str =
    "Implement the plan as specified, it is above in this conversation for your reference.";
const BUILD_TODOS: &str = "To-do's from the plan have already been created. Do not create them again. Mark them as in_progress as you work, starting with the first one. Don't stop until you have completed all the to-dos.";

/// What Build sends: the plan's title (when it has a heading), the
/// instruction to implement it, and — only when the plan carries steps — a
/// note not to recreate the todos. The write-up is referenced, not repeated.
pub fn build_prompt(plan: &Plan) -> String {
    let mut paras: Vec<String> = Vec::new();
    if let Some(title) = plan.markdown.as_deref().and_then(plan_title) {
        paras.push(title);
    }
    paras.push(BUILD_INTRO.to_string());
    if !plan.steps.is_empty() {
        paras.push(BUILD_TODOS.to_string());
    }
    paras.join("\n\n")
}

/// The text of the write-up's first ATX heading, or `None`.
fn plan_title(markdown: &str) -> Option<String> {
    markdown
        .lines()
        .find_map(|line| {
            let rest = line.trim_start().strip_prefix('#')?;
            Some(rest.trim_start_matches('#').trim().to_string())
        })
        .filter(|title| !title.is_empty())
}

/// Whether a Mode choice is a plan mode (`plan`, `planning`, …): mode ids are
/// the harness's own, so match by name.
pub fn is_plan_mode(mode: &str) -> bool {
    mode.to_ascii_lowercase().contains("plan")
}

/// The config with an explicit plan-mode pick dropped, or `None` when the
/// chat isn't in a plan mode (any other pick stays).
pub fn leave_plan_mode(config: &ChatConfig) -> Option<ChatConfig> {
    let in_plan = config
        .model_options
        .get("mode")
        .and_then(|mode| mode.as_str())
        .is_some_and(is_plan_mode);
    in_plan.then(|| {
        let mut config = config.clone();
        config.model_options.remove("mode");
        config
    })
}

/// One step as the sheet paints it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanStepView {
    pub text: String,
    pub done: bool,
    /// The step in flight ([`next_step`]).
    pub current: bool,
}

/// Everything the plan chip and sheet paint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanView {
    /// "Plan 2/5".
    pub title: String,
    /// "1 of 5 done" (only with steps).
    pub progress: Option<String>,
    pub markdown: Option<String>,
    pub steps: Vec<PlanStepView>,
    /// A written plan awaits Build and no turn runs.
    pub can_build: bool,
}

impl PlanView {
    pub fn of(snapshot: &SessionSnapshot, live: bool) -> Option<Self> {
        let transcript = snapshot.transcript();
        let plan = latest_plan(transcript)?;
        let current = next_step(&plan.steps);
        Some(Self {
            title: title(Some(&plan)),
            progress: (!plan.steps.is_empty()).then(|| progress_label(&plan.steps)),
            steps: plan
                .steps
                .iter()
                .enumerate()
                .map(|(ix, item)| PlanStepView {
                    text: item.text.clone(),
                    done: item.done,
                    current: current == Some(ix),
                })
                .collect(),
            markdown: plan.markdown,
            can_build: !live && awaiting_build(transcript),
        })
    }
}

/// A turn is running or waiting on the user, or a send is on its way.
pub fn session_live(session: &SessionHandle) -> bool {
    let composer = session.composer();
    !composer.pending_sends.is_empty()
        || matches!(
            composer.live.indicator,
            ChatIndicator::Working | ChatIndicator::AwaitingInput
        )
}

/// Build: leave plan mode, then send the build prompt as an ordinary send.
/// `false` (nothing sent) while a turn runs or when no written plan awaits.
pub fn build(client: &Client, session: &SessionHandle) -> Result<bool> {
    let snapshot = session.snapshot();
    let transcript = snapshot.transcript();
    let Some(plan) = latest_plan(transcript) else {
        return Ok(false);
    };
    if session_live(session) || !awaiting_build(transcript) {
        return Ok(false);
    }
    let chat_id = session.chat_id();
    if let Some(config) = client
        .session_config(chat_id)
        .as_ref()
        .and_then(leave_plan_mode)
    {
        client.set_session_config(chat_id, &config)?;
    }
    session.send(SendRequest::text(build_prompt(&plan)))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use zeron_doc::{MessageRole, SessionMessageEntry};
    use zeron_proto::{HarnessId, SandboxLevel};

    use super::*;

    fn tool(call: ToolCall) -> MessagePart {
        MessagePart::Tool {
            id: "tool".into(),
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

    fn entry(role: MessageRole, parts: Vec<MessagePart>) -> Arc<Entry> {
        Arc::new(Entry {
            id: "m".into(),
            rev: 0,
            message: Arc::new(SessionMessageEntry {
                id: "m".into(),
                role,
                parts,
                created_at: 0,
                device_id: "d".into(),
                status: None,
                continuation_of: None,
                duration_ms: None,
            }),
            echo: None,
            append: None,
        })
    }

    fn assistant(parts: Vec<MessagePart>) -> Arc<Entry> {
        entry(MessageRole::Assistant, parts)
    }

    fn user(text: &str) -> Arc<Entry> {
        entry(
            MessageRole::User,
            vec![MessagePart::Text {
                id: "t".into(),
                text: text.into(),
            }],
        )
    }

    fn todo(items: &[(&str, bool)]) -> MessagePart {
        tool(ToolCall::Todo {
            items: items.iter().map(|(text, done)| step(text, *done)).collect(),
        })
    }

    fn write_up(markdown: &str) -> MessagePart {
        tool(ToolCall::WriteFile {
            path: "/Users/x/.cursor/plans/fix-it.plan.md".into(),
            content: Some(markdown.into()),
        })
    }

    fn edit(path: &str) -> MessagePart {
        tool(ToolCall::EditFile {
            path: path.into(),
            old_string: None,
            new_string: None,
        })
    }

    fn step(text: &str, done: bool) -> TodoItem {
        let status = if done {
            TodoStatus::Completed
        } else {
            TodoStatus::Pending
        };
        TodoItem::new(text, status)
    }

    #[test]
    fn a_transcript_without_a_plan_has_none() {
        assert_eq!(latest_plan(&[]), None);
        assert_eq!(latest_plan(&[user("no plan here")]), None);
        let source = tool(ToolCall::WriteFile {
            path: "src/main.rs".into(),
            content: Some("fn main() {}".into()),
        });
        assert_eq!(latest_plan(&[assistant(vec![source])]), None);
    }

    #[test]
    fn a_later_step_refresh_keeps_the_earlier_write_up() {
        let transcript = [
            assistant(vec![
                write_up("# Fix it\n\nThe full plan."),
                todo(&[("read", false)]),
            ]),
            assistant(vec![todo(&[("read", true), ("fix", false)])]),
        ];
        let plan = latest_plan(&transcript).unwrap();
        assert_eq!(plan.markdown.as_deref(), Some("# Fix it\n\nThe full plan."));
        assert_eq!(plan.steps, vec![step("read", true), step("fix", false)]);
    }

    #[test]
    fn the_newest_write_up_and_the_newest_list_win() {
        let handoff = tool(ToolCall::Unknown {
            name: "ExitPlanMode".into(),
            input: Some(serde_json::json!({ "plan": "second approach" })),
        });
        let transcript = [
            assistant(vec![write_up("first approach"), todo(&[("a", false)])]),
            assistant(vec![handoff, todo(&[("b", false), ("c", false)])]),
        ];
        let plan = latest_plan(&transcript).unwrap();
        assert_eq!(plan.markdown.as_deref(), Some("second approach"));
        assert_eq!(plan.steps[0].text, "b");
    }

    #[test]
    fn either_half_alone_is_a_plan_but_an_empty_list_is_not() {
        assert!(
            latest_plan(&[assistant(vec![write_up("just prose")])])
                .unwrap()
                .steps
                .is_empty()
        );
        assert_eq!(latest_plan(&[assistant(vec![todo(&[])])]), None);
        let kept = latest_plan(&[assistant(vec![todo(&[("real step", false)]), todo(&[])])]);
        assert_eq!(kept.unwrap().steps.len(), 1);
    }

    #[test]
    fn next_step_follows_the_in_progress_flag_then_the_first_unfinished() {
        assert_eq!(next_step(&[step("a", true), step("b", true)]), None);
        assert_eq!(
            next_step(&[step("a", true), step("b", false), step("c", false)]),
            Some(1)
        );
        let mut flagged = vec![step("a", false), step("b", false), step("c", false)];
        flagged[2] = TodoItem::new("c", TodoStatus::InProgress);
        assert_eq!(next_step(&flagged), Some(2), "the agent can skip ahead");
        flagged[2].done = true;
        assert_eq!(next_step(&flagged), Some(0), "done wins over a stale flag");
    }

    #[test]
    fn progress_and_title_read_as_a_size_before_anything_is_done() {
        assert_eq!(
            progress_label(&[step("a", false), step("b", false)]),
            "2 steps"
        );
        assert_eq!(progress_label(&[step("a", false)]), "1 step");
        assert_eq!(progress_label(&[step("a", true)]), "All steps done");
        assert_eq!(
            progress_label(&[step("a", true), step("b", false)]),
            "1 of 2 done"
        );
        let plan = Plan {
            markdown: None,
            steps: vec![step("a", true), step("b", false), step("c", false)],
        };
        assert_eq!(title(Some(&plan)), "Plan 1/3");
        assert_eq!(title(None), "Plan");
    }

    #[test]
    fn build_prompt_leads_with_the_title_and_notes_the_todos() {
        let plan = Plan {
            markdown: Some("# Refactor the loader\n\nDetails follow.".into()),
            steps: vec![step("read", true), step("fix", false)],
        };
        assert_eq!(
            build_prompt(&plan),
            format!("Refactor the loader\n\n{BUILD_INTRO}\n\n{BUILD_TODOS}")
        );
        let bare = Plan {
            markdown: Some("Just prose, no heading.".into()),
            steps: vec![],
        };
        assert_eq!(build_prompt(&bare), BUILD_INTRO);
    }

    #[test]
    fn awaiting_build_matches_the_shared_predicate() {
        let plan = || write_up("# Build it");
        assert!(awaiting_build(&[assistant(vec![plan()])]));
        assert!(!awaiting_build(&[
            assistant(vec![plan()]),
            user("go ahead"),
            assistant(vec![edit("src/main.rs")]),
        ]));
        assert!(!awaiting_build(&[assistant(vec![
            plan(),
            edit("src/main.rs")
        ])]));
        assert!(awaiting_build(&[assistant(vec![
            edit("src/main.rs"),
            plan()
        ])]));
        assert!(awaiting_build(&[
            assistant(vec![plan()]),
            user("did you make the PR?"),
            assistant(vec![tool(ToolCall::Exec {
                command: "git status".into()
            })]),
        ]));
        assert!(awaiting_build(&[assistant(vec![
            plan(),
            edit("/Users/x/.cursor/plans/build-it.plan.md"),
        ])]));
        assert!(!awaiting_build(&[
            user("go"),
            assistant(vec![todo(&[("build it", false)])])
        ]));
        assert!(!awaiting_build(&[]));
    }

    #[test]
    fn build_leaves_only_a_plan_mode() {
        let config = |mode: Option<&str>| {
            let mut options = serde_json::Map::new();
            options.insert("fast".into(), serde_json::json!("on"));
            if let Some(mode) = mode {
                options.insert("mode".into(), serde_json::json!(mode));
            }
            ChatConfig {
                harness: HarnessId::ClaudeCode,
                model: Some("opus".into()),
                reasoning: None,
                model_options: options,
                sandbox: SandboxLevel::WorkspaceWrite,
                access: Default::default(),
                plan: false,
            }
        };
        let left = leave_plan_mode(&config(Some("plan"))).unwrap();
        assert_eq!(left.model_options.get("mode"), None);
        assert_eq!(
            left.model_options.get("fast"),
            Some(&serde_json::json!("on"))
        );
        assert!(leave_plan_mode(&config(Some("Planning"))).is_some());
        assert_eq!(leave_plan_mode(&config(Some("bypassPermissions"))), None);
        assert_eq!(leave_plan_mode(&config(None)), None);
    }

    #[test]
    fn the_view_marks_the_step_in_flight_and_offers_build_only_when_idle() {
        let mut steps = vec![step("read", true), step("fix", false), step("ship", false)];
        steps[2] = TodoItem::new("ship", TodoStatus::InProgress);
        let entries = vec![assistant(vec![
            write_up("# Ship it"),
            tool(ToolCall::Todo { items: steps }),
        ])];
        let snapshot = SessionSnapshot {
            transcript_len: entries.len(),
            entries,
            index: Arc::new(HashMap::new()),
            ..Default::default()
        };
        let view = PlanView::of(&snapshot, false).unwrap();
        assert_eq!(view.title, "Plan 1/3");
        assert_eq!(view.progress.as_deref(), Some("1 of 3 done"));
        assert_eq!(view.markdown.as_deref(), Some("# Ship it"));
        assert_eq!(
            view.steps.iter().map(|s| s.current).collect::<Vec<_>>(),
            [false, false, true]
        );
        assert!(view.can_build);
        assert!(
            !PlanView::of(&snapshot, true).unwrap().can_build,
            "not while a turn runs"
        );
        assert_eq!(PlanView::of(&SessionSnapshot::default(), false), None);
    }
}
