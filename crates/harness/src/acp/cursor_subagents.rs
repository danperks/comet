//! Cursor subagent transcripts on the ACP path.
//!
//! `cursor-agent acp` streams a subagent's whole transcript to a client that
//! negotiates its `subagents` capability. Read from `9724.index.js` of
//! 2026.11.22-0f6fb38 and confirmed against the running CLI:
//!
//! - **Negotiation.** `clientCapabilities._meta.subagents`, `true` or an
//!   object. The CLI also reads a top-level `clientCapabilities.subagents`,
//!   but its ACP SDK (0.14.1) drops that key before the check, so today only
//!   `_meta` turns it on. The answer then carries
//!   `agentCapabilities.sessionCapabilities.subagents`.
//! - **Spawn.** The task tool call (`rawInput._toolName: "task"`, titled
//!   `Task: <description>`) opens on the spawning session, and the same
//!   session then gets `subagent_spawned { subagentSessionId, name, task,
//!   _meta.cursor: { toolCallId, agentId, model? } }`, where `toolCallId` is
//!   that task call. A subagent's own spawn is announced on the subagent's
//!   session.
//! - **Transcript.** The child's `agent_message_chunk`, `agent_thought_chunk`,
//!   `tool_call` and `tool_call_update` are ordinary `session/update`s whose
//!   `sessionId` is `subagentSessionId` (the agent id; `<agentId>.<n>` for
//!   its n-th resumed run).
//! - **End.** `subagent_state_update { subagentSessionId, state }` on the
//!   spawning session. Every state is terminal: `completed`, `failed`,
//!   `cancelled`, or `disconnected` (cancelled, and not seen to stop within
//!   10s). A background task's tool call completes at once
//!   (`rawOutput.isBackground`) while its child streams on, and
//!   `session/prompt` is answered only when every child of the turn is
//!   terminal.
//! - **Permissions.** A child's web search and fetch approvals are
//!   `session/request_permission` under the child's session id; its shell,
//!   edit and MCP approvals come under the top-level session's.
//! - **Extensions.** Every session, a subagent's too, follows a finished
//!   todo, task or image tool call with its `cursor/*` request (see
//!   [`super::cursor_ext`]). Those name the tool call and no session, so
//!   which subagent made a call is kept here ([`CursorSubagents::owner`]).
//!
//! All of it maps to the [`AgentEvent::Subagent`] contract the SDK-backed
//! Cursor harness and Claude share: the task call becomes the spawn chip
//! (`Agent: <description>`), and the child's events are tagged with that
//! call's id, opened by the task as the child's first user message and
//! closed by a tagged `Done`. A subagent's subagent is tagged once per
//! level, outermost first.

use std::collections::HashMap;

use serde_json::{Map, Value, json};
use zeron_proto::{AgentEvent, DoneStatus, ToolCall};

use super::normalize::{OUTPUT_CAP, cap_text, map_update};

/// Ask for subagent transcripts in `initialize`'s `clientCapabilities`.
pub(crate) fn advertise(capabilities: &mut Value) {
    capabilities["subagents"] = json!({});
    capabilities["_meta"]["subagents"] = json!({});
}

/// A task tool call, which is a spawn chip once a subagent is announced for
/// it. Until then (and for a task that never starts one) it stays the plain
/// `Task: …` chip.
#[derive(Default)]
struct Task {
    description: Option<String>,
    input: Option<Value>,
    /// What `subagent_spawned` said of the child, kept on the chip's input:
    /// its `model` and `subagent_type`. `cursor/task` adds what only it
    /// says once the call is over ([`CursorSubagents::finished_task`]).
    child: Map<String, Value>,
    spawned: bool,
    resolved: bool,
}

impl Task {
    fn chip(&self) -> ToolCall {
        let mut input = match &self.input {
            Some(Value::Object(input)) => input.clone(),
            _ => Map::new(),
        };
        input.extend(self.child.clone());
        ToolCall::Unknown {
            name: match &self.description {
                Some(description) => format!("Agent: {description}"),
                None => "Agent".into(),
            },
            input: (!input.is_empty()).then_some(Value::Object(input)),
        }
    }
}

struct Child {
    /// The task calls that lead to this subagent, from the chat's own down
    /// to the one that started it.
    path: Vec<String>,
    settled: bool,
}

pub(crate) struct CursorSubagents {
    /// The run's own ACP session.
    session_id: String,
    /// Subagents by their ACP session id.
    children: HashMap<String, Child>,
    /// Task tool calls by id, whichever session made them.
    tasks: HashMap<String, Task>,
    /// The subagent session each subagent's tool call was made on, by the
    /// call's id. The run's own calls are not kept.
    calls: HashMap<String, String>,
}

impl CursorSubagents {
    pub(crate) fn new(session_id: String) -> Self {
        Self {
            session_id,
            children: HashMap::new(),
            tasks: HashMap::new(),
            calls: HashMap::new(),
        }
    }

    /// The session a message names when that is one of this run's subagents,
    /// else `own`: a subagent's updates and permission requests belong to
    /// the run as much as the top-level session's do.
    pub(crate) fn session_for<'a>(&self, params: &'a Value, own: &'a str) -> &'a str {
        params
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|session| self.children.contains_key(*session))
            .unwrap_or(own)
    }

    /// The events of one notification, for the run's session or any of its
    /// subagents'. Another session's are dropped.
    pub(crate) fn map(&mut self, method: &str, params: &Value) -> Vec<AgentEvent> {
        if method != "session/update" {
            return Vec::new();
        }
        let session = params.get("sessionId").and_then(Value::as_str);
        let (path, settled) = match session.and_then(|session| self.children.get(session)) {
            Some(child) => (child.path.clone(), child.settled),
            None if session == Some(self.session_id.as_str()) => (Vec::new(), false),
            None => return Vec::new(),
        };
        let update = params.get("update").unwrap_or(&Value::Null);
        let events = match update.get("sessionUpdate").and_then(Value::as_str) {
            Some("subagent_spawned") => self.spawned(&path, update),
            Some("subagent_state_update") => return self.settled(update),
            // A frame that raced its subagent's end.
            _ if settled => Vec::new(),
            _ => {
                let mut events = self.transcript(update);
                if !path.is_empty() {
                    if let (Some(session), Some(call)) = (session, nonempty(update, "toolCallId")) {
                        self.calls.insert(call.to_owned(), session.to_owned());
                    }
                    // A subagent has a transcript and nothing else: no
                    // title, mode, commands or usage of its own.
                    events.retain(|event| {
                        matches!(
                            event,
                            AgentEvent::TextDelta { .. }
                                | AgentEvent::ReasoningDelta { .. }
                                | AgentEvent::ToolCall { .. }
                                | AgentEvent::ToolResult { .. }
                        )
                    });
                }
                events
            }
        };
        events.into_iter().map(|event| tag(&path, event)).collect()
    }

    /// The subagent whose session made tool call `id`, by its session id;
    /// `None` for a call of the run's own session.
    pub(crate) fn owner(&self, id: &str) -> Option<&str> {
        self.calls.get(id).map(String::as_str)
    }

    /// `events` about a tool call of subagent `session`, a `cursor/*`
    /// request's, as that subagent's: tagged like its transcript, and
    /// dropped once it is over.
    pub(crate) fn attributed(&self, session: &str, events: Vec<AgentEvent>) -> Vec<AgentEvent> {
        match self.children.get(session) {
            Some(child) if !child.settled => events
                .into_iter()
                .map(|event| tag(&child.path, event))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The spawn chip of task call `id` once `cursor/task` has `said` the
    /// rest of it (the agent's id, how long it ran), which stays on the chip
    /// from here on. What `subagent_spawned` said stands: the model is the
    /// one the child ran on, not the one the task asked for. `None` for a
    /// task no subagent was announced for, which is not a spawn chip.
    pub(crate) fn finished_task(&mut self, id: &str, said: Map<String, Value>) -> Option<ToolCall> {
        let task = self.tasks.get_mut(id).filter(|task| task.spawned)?;
        for (key, value) in said {
            task.child.entry(key).or_insert(value);
        }
        Some(task.chip())
    }

    /// Settle the subagents still running when the run's process or turn
    /// goes away without their `subagent_state_update`, innermost first.
    pub(crate) fn finish_open(&mut self, status: DoneStatus) -> Vec<AgentEvent> {
        let mut open: Vec<&mut Child> = self
            .children
            .values_mut()
            .filter(|child| !child.settled)
            .collect();
        open.sort_by(|a, b| b.path.len().cmp(&a.path.len()).then(a.path.cmp(&b.path)));
        open.into_iter()
            .map(|child| {
                child.settled = true;
                tag(&child.path, done(status))
            })
            .collect()
    }

    /// One session's transcript update, with a task call that has a
    /// subagent shown as its spawn chip.
    fn transcript(&mut self, update: &Value) -> Vec<AgentEvent> {
        let mut events = map_update(update);
        let Some(id) = nonempty(update, "toolCallId") else {
            return events;
        };
        let raw = update.get("rawInput").filter(|raw| raw.is_object());
        if raw.and_then(|raw| nonempty(raw, "_toolName")) == Some("task") {
            let task = self.tasks.entry(id.to_owned()).or_default();
            task.input = raw.cloned();
            if let Some(description) = description(update) {
                task.description = Some(description);
            }
        }
        let Some(task) = self.tasks.get_mut(id) else {
            return events;
        };
        // A task reports a failure as a completed call with an error.
        let error = update
            .get("rawOutput")
            .and_then(|output| nonempty(output, "error"));
        for event in &mut events {
            match event {
                AgentEvent::ToolCall { call, .. } if task.spawned => *call = task.chip(),
                AgentEvent::ToolResult {
                    is_error, output, ..
                } => {
                    task.resolved = true;
                    if let Some(error) = error.filter(|_| task.spawned) {
                        *is_error = true;
                        *output = Some(cap_text(error, OUTPUT_CAP));
                    }
                }
                _ => {}
            }
        }
        events
    }

    /// `subagent_spawned` on the session whose task calls are `path`.
    fn spawned(&mut self, path: &[String], update: &Value) -> Vec<AgentEvent> {
        let Some(session) = nonempty(update, "subagentSessionId") else {
            return Vec::new();
        };
        let meta = update.get("_meta").and_then(|meta| meta.get("cursor"));
        let task_id = meta.and_then(|meta| nonempty(meta, "toolCallId"));
        let mut events = Vec::new();
        if let Some(id) = task_id {
            let task = self.tasks.entry(id.to_owned()).or_default();
            task.spawned = true;
            if let Some(model) = meta.and_then(|meta| nonempty(meta, "model")) {
                task.child.insert("model".into(), model.into());
            }
            if let Some(kind) = nonempty(update, "name") {
                task.child.insert("subagent_type".into(), kind.into());
            }
            // The chip turns into a spawn here, before any of the child's
            // events: the engine opens a subagent's transcript only for a
            // spawn chip it has already seen. A background task's call can
            // be over by now, and is not reopened.
            if !task.resolved {
                events.push(AgentEvent::ToolCall {
                    id: id.to_owned(),
                    call: task.chip(),
                });
            }
        }
        // With no task call named there is no chip to open a transcript
        // under: the child's events are tagged with its own session id, which
        // keeps them out of the parent's reply and in the run's journal.
        let mut child_path = path.to_vec();
        child_path.push(task_id.unwrap_or(session).to_owned());
        if let Some(task) = nonempty(update, "task") {
            events.push(AgentEvent::Subagent {
                parent_tool_use_id: child_path[path.len()].clone(),
                event: Box::new(AgentEvent::UserMessage {
                    text: task.to_owned(),
                }),
            });
        }
        self.children.insert(
            session.to_owned(),
            Child {
                path: child_path,
                settled: false,
            },
        );
        events
    }

    /// `subagent_state_update`: the subagent it names is over.
    fn settled(&mut self, update: &Value) -> Vec<AgentEvent> {
        let Some(child) = nonempty(update, "subagentSessionId")
            .and_then(|session| self.children.get_mut(session))
        else {
            return Vec::new();
        };
        if std::mem::replace(&mut child.settled, true) {
            return Vec::new();
        }
        let status = match update.get("state").and_then(Value::as_str) {
            Some("failed") => DoneStatus::Errored,
            Some("cancelled" | "disconnected") => DoneStatus::Interrupted,
            _ => DoneStatus::Completed,
        };
        vec![tag(&child.path, done(status))]
    }
}

/// A task call's description: its `rawInput.description`, else its title
/// without the `Task: ` the CLI puts in front. The CLI's stand-in for a
/// task with none ("Subagent task") is not one.
fn description(update: &Value) -> Option<String> {
    update
        .get("rawInput")
        .and_then(|raw| nonempty(raw, "description"))
        .or_else(|| {
            let title = nonempty(update, "title")?;
            Some(title.strip_prefix("Task:").unwrap_or(title))
        })
        .map(str::trim)
        .filter(|description| !description.is_empty() && *description != "Subagent task")
        .map(str::to_owned)
}

fn nonempty<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str().filter(|text| !text.is_empty())
}

fn done(status: DoneStatus) -> AgentEvent {
    AgentEvent::Done {
        status,
        result: None,
        error: None,
        session_id: None,
    }
}

/// Attribute `event` to the subagent reached through the task calls `path`.
fn tag(path: &[String], event: AgentEvent) -> AgentEvent {
    path.iter()
        .rev()
        .fold(event, |event, parent| AgentEvent::Subagent {
            parent_tool_use_id: parent.clone(),
            event: Box::new(event),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PARENT: &str = "parent-session";

    fn update(session: &str, update: Value) -> Value {
        json!({ "sessionId": session, "update": update })
    }

    fn map(tracker: &mut CursorSubagents, session: &str, body: Value) -> Vec<AgentEvent> {
        tracker.map("session/update", &update(session, body))
    }

    fn task_call(id: &str, description: &str) -> Value {
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": id,
            "title": format!("Task: {description}"),
            "kind": "other",
            "status": "pending",
            "rawInput": { "_toolName": "task", "prompt": "do it", "description": description },
        })
    }

    fn spawned(session: &str, task: &str) -> Value {
        json!({
            "sessionUpdate": "subagent_spawned",
            "subagentSessionId": session,
            "name": "explore",
            "task": "do it",
            "capabilities": {},
            "_meta": { "cursor": { "toolCallId": task, "agentId": session, "model": "composer-2.5" } },
        })
    }

    fn state(session: &str, state: &str) -> Value {
        json!({
            "sessionUpdate": "subagent_state_update",
            "subagentSessionId": session,
            "state": state,
        })
    }

    fn text(text: &str) -> Value {
        json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": text },
        })
    }

    fn tagged(parent: &str, event: AgentEvent) -> AgentEvent {
        AgentEvent::Subagent {
            parent_tool_use_id: parent.into(),
            event: Box::new(event),
        }
    }

    /// A tracker with one running subagent, `child-1`, under task `task-1`.
    fn with_child() -> CursorSubagents {
        let mut tracker = CursorSubagents::new(PARENT.into());
        map(&mut tracker, PARENT, task_call("task-1", "Scan the repo"));
        map(&mut tracker, PARENT, spawned("child-1", "task-1"));
        tracker
    }

    #[test]
    fn both_capability_shapes_are_advertised() {
        let mut capabilities = json!({ "terminal": false });
        advertise(&mut capabilities);
        assert_eq!(
            capabilities,
            json!({ "terminal": false, "subagents": {}, "_meta": { "subagents": {} } })
        );
        // Other `_meta` entries stay.
        let mut capabilities = json!({ "_meta": { "terminal-auth": true } });
        advertise(&mut capabilities);
        assert_eq!(capabilities["_meta"]["terminal-auth"], true);
        assert_eq!(capabilities["_meta"]["subagents"], json!({}));
    }

    #[test]
    fn only_cursors_initialize_asks_for_subagents() {
        use zeron_proto::HarnessId;
        let capabilities =
            |harness| super::super::initialize_params(harness)["clientCapabilities"].take();
        let cursor = capabilities(HarnessId::Cursor);
        assert_eq!(cursor["subagents"], json!({}));
        assert_eq!(cursor["_meta"]["subagents"], json!({}));
        for harness in [HarnessId::Grok, HarnessId::Devin, HarnessId::Codex] {
            let other = capabilities(harness);
            assert!(other.get("subagents").is_none(), "{harness:?}");
            assert!(other.pointer("/_meta/subagents").is_none(), "{harness:?}");
        }
    }

    #[test]
    fn a_task_is_a_plain_chip_until_its_subagent_is_announced() {
        let mut tracker = CursorSubagents::new(PARENT.into());
        let events = map(&mut tracker, PARENT, task_call("task-1", "Scan the repo"));
        assert!(matches!(
            events.as_slice(),
            [AgentEvent::ToolCall { id, call: ToolCall::Unknown { name, .. } }]
                if id == "task-1" && name == "Task: Scan the repo"
        ));

        let events = map(&mut tracker, PARENT, spawned("child-1", "task-1"));
        let [AgentEvent::ToolCall { id, call }, opening] = events.as_slice() else {
            panic!("{events:?}");
        };
        assert_eq!(id, "task-1");
        assert!(call.is_subagent_spawn());
        assert!(matches!(call, ToolCall::Unknown { name, .. } if name == "Agent: Scan the repo"));
        assert_eq!(call.subagent_model(), Some("composer-2.5"));
        let ToolCall::Unknown {
            input: Some(input), ..
        } = call
        else {
            panic!("{call:?}");
        };
        assert_eq!(input["subagent_type"], "explore");
        assert_eq!(input["prompt"], "do it");
        assert_eq!(
            opening,
            &tagged(
                "task-1",
                AgentEvent::UserMessage {
                    text: "do it".into()
                }
            )
        );
    }

    #[test]
    fn a_child_sessions_updates_are_tagged_with_its_task_call() {
        let mut tracker = with_child();
        assert_eq!(
            map(&mut tracker, "child-1", text("found it")),
            vec![tagged(
                "task-1",
                AgentEvent::TextDelta {
                    text: "found it".into()
                }
            )]
        );
        let thought = json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": { "type": "text", "text": "hmm" },
        });
        assert_eq!(
            map(&mut tracker, "child-1", thought),
            vec![tagged(
                "task-1",
                AgentEvent::ReasoningDelta { text: "hmm".into() }
            )]
        );
        let tool = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "read-1",
            "title": "Read README.md",
            "kind": "read",
            "status": "pending",
            "rawInput": { "path": "/w/README.md" },
        });
        assert_eq!(
            map(&mut tracker, "child-1", tool),
            vec![tagged(
                "task-1",
                AgentEvent::ToolCall {
                    id: "read-1".into(),
                    call: ToolCall::ReadFile {
                        path: "/w/README.md".into()
                    },
                }
            )]
        );
        let result = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "read-1",
            "status": "completed",
        });
        assert!(matches!(
            map(&mut tracker, "child-1", result).as_slice(),
            [AgentEvent::Subagent { parent_tool_use_id, event }]
                if parent_tool_use_id == "task-1"
                    && matches!(event.as_ref(), AgentEvent::ToolResult { id, is_error: false, .. } if id == "read-1")
        ));
        // The parent's own text stays the parent's.
        assert_eq!(
            map(&mut tracker, PARENT, text("waiting")),
            vec![AgentEvent::TextDelta {
                text: "waiting".into()
            }]
        );
    }

    #[test]
    fn a_child_session_carries_a_transcript_and_nothing_else() {
        let mut tracker = with_child();
        let title = json!({ "sessionUpdate": "session_info_update", "title": "Child" });
        assert!(map(&mut tracker, "child-1", title.clone()).is_empty());
        assert_eq!(
            map(&mut tracker, PARENT, title),
            vec![AgentEvent::TitleChanged {
                title: "Child".into()
            }]
        );
    }

    #[test]
    fn sessions_the_run_does_not_know_are_dropped() {
        let mut tracker = with_child();
        assert!(map(&mut tracker, "someone-else", text("not ours")).is_empty());
        assert!(map(&mut tracker, "someone-else", spawned("child-9", "task-9")).is_empty());
        assert!(map(&mut tracker, "child-9", text("still not ours")).is_empty());
        assert!(
            tracker
                .map(
                    "session/update",
                    &json!({ "update": text("no session at all") })
                )
                .is_empty()
        );
        assert!(
            tracker
                .map(
                    "_x.ai/session_notification",
                    &update(PARENT, text("another channel"))
                )
                .is_empty()
        );
    }

    #[test]
    fn concurrent_subagents_keep_to_their_own_task_calls() {
        let mut tracker = CursorSubagents::new(PARENT.into());
        map(&mut tracker, PARENT, task_call("task-a", "A"));
        map(&mut tracker, PARENT, task_call("task-b", "B"));
        map(&mut tracker, PARENT, spawned("child-a", "task-a"));
        map(&mut tracker, PARENT, spawned("child-b", "task-b"));
        for (session, parent, said) in [
            ("child-b", "task-b", "b1"),
            ("child-a", "task-a", "a1"),
            ("child-b", "task-b", "b2"),
        ] {
            assert_eq!(
                map(&mut tracker, session, text(said)),
                vec![tagged(parent, AgentEvent::TextDelta { text: said.into() })]
            );
        }
        // One ending leaves the other running.
        assert_eq!(
            map(&mut tracker, PARENT, state("child-a", "completed")),
            vec![tagged("task-a", done(DoneStatus::Completed))]
        );
        assert_eq!(
            map(&mut tracker, "child-b", text("b3")),
            vec![tagged(
                "task-b",
                AgentEvent::TextDelta { text: "b3".into() }
            )]
        );
    }

    #[test]
    fn every_state_ends_the_subagent_once() {
        for (name, status) in [
            ("completed", DoneStatus::Completed),
            ("failed", DoneStatus::Errored),
            ("cancelled", DoneStatus::Interrupted),
            ("disconnected", DoneStatus::Interrupted),
        ] {
            let mut tracker = with_child();
            assert_eq!(
                map(&mut tracker, PARENT, state("child-1", name)),
                vec![tagged("task-1", done(status))],
                "{name}"
            );
            assert!(map(&mut tracker, PARENT, state("child-1", name)).is_empty());
            // A frame that raced the end does not reopen the transcript.
            assert!(map(&mut tracker, "child-1", text("late")).is_empty());
            assert!(tracker.finish_open(DoneStatus::Errored).is_empty());
        }
        // A state for a subagent never announced settles nothing.
        let mut tracker = with_child();
        assert!(map(&mut tracker, PARENT, state("child-9", "completed")).is_empty());
    }

    #[test]
    fn a_background_task_ends_before_its_subagent_does() {
        let mut tracker = with_child();
        let finished = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "task-1",
            "status": "completed",
            "rawOutput": { "durationMs": 37, "isBackground": true },
        });
        assert!(matches!(
            map(&mut tracker, PARENT, finished).as_slice(),
            [AgentEvent::ToolResult { id, is_error: false, output: None, .. }] if id == "task-1"
        ));
        assert_eq!(
            map(&mut tracker, "child-1", text("still going")),
            vec![tagged(
                "task-1",
                AgentEvent::TextDelta {
                    text: "still going".into()
                }
            )]
        );
        assert_eq!(
            map(&mut tracker, PARENT, state("child-1", "completed")),
            vec![tagged("task-1", done(DoneStatus::Completed))]
        );
    }

    #[test]
    fn a_task_that_fails_is_a_failed_spawn_chip() {
        let mut tracker = with_child();
        map(&mut tracker, PARENT, state("child-1", "failed"));
        let finished = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "task-1",
            "status": "completed",
            "rawOutput": { "error": "the model gave up" },
        });
        assert!(matches!(
            map(&mut tracker, PARENT, finished).as_slice(),
            [AgentEvent::ToolResult { id, is_error: true, output: Some(output), .. }]
                if id == "task-1" && output == "the model gave up"
        ));
    }

    #[test]
    fn a_later_refresh_keeps_the_spawn_chip() {
        let mut tracker = with_child();
        // A refresh that repeats the title without the description.
        let refresh = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "task-1",
            "title": "Task: Subagent task",
            "rawInput": { "_toolName": "task" },
        });
        let events = map(&mut tracker, PARENT, refresh);
        let [AgentEvent::ToolCall { call, .. }] = events.as_slice() else {
            panic!("{events:?}");
        };
        assert!(matches!(call, ToolCall::Unknown { name, .. } if name == "Agent: Scan the repo"));
        assert_eq!(call.subagent_model(), Some("composer-2.5"));
    }

    #[test]
    fn a_spawn_announced_ahead_of_its_task_call_still_opens_a_chip() {
        let mut tracker = CursorSubagents::new(PARENT.into());
        let events = map(&mut tracker, PARENT, spawned("child-1", "task-1"));
        assert!(matches!(
            events.as_slice(),
            [AgentEvent::ToolCall { id, call }, AgentEvent::Subagent { .. }]
                if id == "task-1" && call.is_subagent_spawn()
        ));
        let events = map(&mut tracker, PARENT, task_call("task-1", "Scan the repo"));
        assert!(matches!(
            events.as_slice(),
            [AgentEvent::ToolCall { call: ToolCall::Unknown { name, .. }, .. }]
                if name == "Agent: Scan the repo"
        ));
    }

    #[test]
    fn a_spawn_naming_no_task_call_stays_out_of_the_parents_reply() {
        let mut tracker = CursorSubagents::new(PARENT.into());
        let announced = json!({
            "sessionUpdate": "subagent_spawned",
            "subagentSessionId": "child-1",
            "name": "explore",
            "task": "",
        });
        assert!(map(&mut tracker, PARENT, announced).is_empty());
        assert_eq!(
            map(&mut tracker, "child-1", text("orphan")),
            vec![tagged(
                "child-1",
                AgentEvent::TextDelta {
                    text: "orphan".into()
                }
            )]
        );
    }

    #[test]
    fn a_subagents_subagent_is_tagged_once_per_level() {
        let mut tracker = with_child();
        // The child's own task call is a chip in the child's transcript.
        let events = map(&mut tracker, "child-1", task_call("task-2", "Dig deeper"));
        assert!(matches!(
            events.as_slice(),
            [AgentEvent::Subagent { parent_tool_use_id, event }]
                if parent_tool_use_id == "task-1"
                    && matches!(event.as_ref(), AgentEvent::ToolCall { id, .. } if id == "task-2")
        ));
        // …and its subagent is announced on the child's session.
        let events = map(&mut tracker, "child-1", spawned("grandchild-1", "task-2"));
        assert!(matches!(
            &events[0],
            AgentEvent::Subagent { parent_tool_use_id, event }
                if parent_tool_use_id == "task-1"
                    && matches!(event.as_ref(), AgentEvent::ToolCall { id, call } if id == "task-2" && call.is_subagent_spawn())
        ));
        let nested = |event| tagged("task-1", tagged("task-2", event));
        assert_eq!(
            events[1],
            nested(AgentEvent::UserMessage {
                text: "do it".into()
            })
        );
        assert_eq!(
            map(&mut tracker, "grandchild-1", text("deep")),
            vec![nested(AgentEvent::TextDelta {
                text: "deep".into()
            })]
        );
        // The grandchild ending does not end the child.
        assert_eq!(
            map(&mut tracker, "child-1", state("grandchild-1", "completed")),
            vec![nested(done(DoneStatus::Completed))]
        );
        assert_eq!(
            map(&mut tracker, "child-1", text("back")),
            vec![tagged(
                "task-1",
                AgentEvent::TextDelta {
                    text: "back".into()
                }
            )]
        );
    }

    #[test]
    fn open_subagents_settle_innermost_first_when_the_run_goes_away() {
        let mut tracker = with_child();
        map(&mut tracker, "child-1", task_call("task-2", "Dig deeper"));
        map(&mut tracker, "child-1", spawned("grandchild-1", "task-2"));
        map(&mut tracker, PARENT, task_call("task-3", "Done already"));
        map(&mut tracker, PARENT, spawned("child-3", "task-3"));
        map(&mut tracker, PARENT, state("child-3", "completed"));
        assert_eq!(
            tracker.finish_open(DoneStatus::Interrupted),
            vec![
                tagged("task-1", tagged("task-2", done(DoneStatus::Interrupted))),
                tagged("task-1", done(DoneStatus::Interrupted)),
            ]
        );
        assert!(tracker.finish_open(DoneStatus::Interrupted).is_empty());
    }

    #[test]
    fn a_subagents_tool_calls_are_known_as_its_own() {
        let mut tracker = with_child();
        let tool = |id: &str| {
            json!({
                "sessionUpdate": "tool_call",
                "toolCallId": id,
                "title": "Update TODOs",
                "kind": "other",
                "status": "pending",
            })
        };
        map(&mut tracker, PARENT, tool("todo-p"));
        map(&mut tracker, "child-1", tool("todo-c"));
        map(&mut tracker, "child-1", task_call("task-2", "Dig deeper"));
        assert_eq!(tracker.owner("todo-c"), Some("child-1"));
        assert_eq!(tracker.owner("task-2"), Some("child-1"));
        // The run's own calls, its task call among them, have no owner.
        assert_eq!(tracker.owner("todo-p"), None);
        assert_eq!(tracker.owner("task-1"), None);
        assert_eq!(tracker.owner("never-seen"), None);

        let said = || vec![AgentEvent::TextDelta { text: "x".into() }];
        assert_eq!(
            tracker.attributed("child-1", said()),
            vec![tagged("task-1", AgentEvent::TextDelta { text: "x".into() })]
        );
        // Over, it takes nothing more; nor does a session never announced.
        map(&mut tracker, PARENT, state("child-1", "completed"));
        assert!(tracker.attributed("child-1", said()).is_empty());
        assert!(tracker.attributed("child-9", said()).is_empty());
    }

    #[test]
    fn what_cursor_task_says_stays_on_the_spawn_chip() {
        let said = || {
            let Value::Object(said) = json!({
                "model": "the-model-asked-for",
                "subagent_type": "shell",
                "agentId": "child-1",
                "durationMs": 1234,
            }) else {
                unreachable!()
            };
            said
        };
        let mut tracker = with_child();
        let chip = tracker.finished_task("task-1", said()).unwrap();
        assert!(matches!(&chip, ToolCall::Unknown { name, .. } if name == "Agent: Scan the repo"));
        // The child's own model and type stand; the rest is added.
        assert_eq!(chip.subagent_model(), Some("composer-2.5"));
        let ToolCall::Unknown {
            input: Some(input), ..
        } = &chip
        else {
            panic!("{chip:?}");
        };
        assert_eq!(input["subagent_type"], "explore");
        assert_eq!(input["agentId"], "child-1");
        assert_eq!(input["durationMs"], 1234);
        assert_eq!(input["prompt"], "do it");
        // …and is still there on a later refresh of the call.
        let refresh = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "task-1",
            "title": "Task: Scan the repo",
        });
        assert!(matches!(
            map(&mut tracker, PARENT, refresh).as_slice(),
            [AgentEvent::ToolCall { call, .. }] if *call == chip
        ));

        // A task with no subagent announced is not a spawn chip.
        let mut tracker = CursorSubagents::new(PARENT.into());
        map(&mut tracker, PARENT, task_call("task-1", "Scan the repo"));
        assert!(tracker.finished_task("task-1", said()).is_none());
        assert!(tracker.finished_task("task-9", said()).is_none());
    }

    #[test]
    fn a_subagents_session_is_the_runs_for_requests_too() {
        let tracker = with_child();
        let ask = |session: &str| json!({ "sessionId": session, "toolCall": {} });
        assert_eq!(tracker.session_for(&ask("child-1"), PARENT), "child-1");
        assert_eq!(tracker.session_for(&ask(PARENT), PARENT), PARENT);
        assert_eq!(tracker.session_for(&ask("someone-else"), PARENT), PARENT);
        assert_eq!(tracker.session_for(&json!({}), PARENT), PARENT);
    }
}
