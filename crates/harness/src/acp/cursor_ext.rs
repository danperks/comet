//! Cursor's ACP extension methods (`cursor/*`), as `cursor-agent acp` sends
//! them. Wire shapes read from cursor-agent 2026.11.22-0f6fb38
//! (`9724.index.js`: `src/acp/interaction-handlers/ask-question-handler.ts`,
//! `create-plan-handler.ts`, `session-update-presenter.ts`).
//!
//! All five are JSON-RPC **requests** (`connection.extMethod`, the method
//! name as is, no `_` prefix), never notifications, and none carries a
//! `sessionId`:
//!
//! - `cursor/ask_question` blocks the tool. Params `{toolCallId, title?,
//!   questions: [{id, prompt, options: [{id, label}], allowMultiple}]}`.
//!   Result `{outcome: {outcome: "answered", answers: [{questionId,
//!   selectedOptionIds}]}}`, `{outcome: {outcome: "skipped", reason?}}` or
//!   `{outcome: {outcome: "cancelled"}}`. There is no free-text field either
//!   way: the model reads a skip's `reason`, so that is where an answer in
//!   the person's own words goes.
//! - `cursor/create_plan` blocks the tool. Params `{toolCallId, name?,
//!   overview?, plan, todos: [{id, content, status}], isProject?, phases?:
//!   [{name, todos}]}`. Result `{outcome: {outcome: "accepted", planUri?}}`,
//!   `{outcome: {outcome: "rejected", reason?}}` or `{outcome: {outcome:
//!   "cancelled"}}`. Accepted without a `planUri`, the CLI writes the plan
//!   document itself.
//! - `cursor/update_todos` `{toolCallId, todos: [{id, content, status}],
//!   merge}`, `cursor/task` `{toolCallId, description, prompt, subagentType,
//!   model?, agentId?, durationMs?}` and `cursor/generate_image`
//!   `{toolCallId, description, filePath?, referenceImagePaths?}` follow the
//!   tool's `tool_call_update` `completed`. The CLI does not wait for the
//!   result or read it; only a failure is logged.
//!
//! Anything else under `cursor/` is left to the generic handler, which
//! answers method-not-found. The CLI takes that for an unsupported client
//! and falls back (a permission prompt per question, its own plan file).
//!
//! A subagent's session sends the same requests about its own tool calls
//! (see [`super::cursor_subagents`]). What one adds to the transcript goes
//! under the subagent that made the call, a subagent keeps a todo list of
//! its own, and a task that started a subagent stays its spawn chip.

use std::collections::HashMap;
use std::sync::Arc;

use base64::Engine as _;
use serde_json::{Map, Value, json};
use zeron_proto::{
    AccessMode, AgentEvent, HarnessId, IMAGE_MAX_BYTES, LIVE_PLAN_TOOL_ID, TodoItem, TodoStatus,
    ToolCall, ToolResultImage, UserInputAnswer, UserInputQuestion,
};

use super::cursor_subagents::CursorSubagents;
use super::normalize::typed_call;
use super::{PendingQuestions, RequestInputFn};
use crate::approval;
use crate::jsonrpc::RpcClient;

const ASK_QUESTION: &str = "cursor/ask_question";
const CREATE_PLAN: &str = "cursor/create_plan";
const UPDATE_TODOS: &str = "cursor/update_todos";
const TASK: &str = "cursor/task";
const GENERATE_IMAGE: &str = "cursor/generate_image";

/// Chips for a plan or a todo update that names no tool call to land on.
const PLAN_CHIP: &str = "cursor-plan";
const TODOS_CHIP: &str = "cursor-todos";

/// Longest skip reason sent back, in characters.
const REASON_MAX: usize = 2000;

/// What a Cursor run keeps between extension calls: its todo list.
/// `cursor/create_plan` starts it, and a `cursor/update_todos` with `merge`
/// carries only the items that changed.
#[derive(Default)]
pub(super) struct State {
    todos: Vec<Todo>,
    /// The same for each subagent that keeps a list, by its session id.
    subagents: HashMap<String, State>,
}

impl State {
    /// The state of a run of `harness`: only Cursor's runs have one, so only
    /// they have the extension methods answered.
    pub(super) fn for_harness(harness: HarnessId) -> Option<Self> {
        (harness == HarnessId::Cursor).then(Self::default)
    }

    /// The state of the session a tool call was made on: subagent `owner`'s,
    /// else the run's own.
    fn of(&mut self, owner: Option<&str>) -> &mut State {
        match owner {
            Some(session) => self.subagents.entry(session.to_owned()).or_default(),
            None => self,
        }
    }
}

struct Todo {
    id: String,
    content: String,
    status: String,
}

/// What an extension call comes to: what it adds to the transcript, and its
/// answer.
struct Handled {
    events: Vec<AgentEvent>,
    reply: Reply,
}

enum Reply {
    Now(Value),
    /// Asked of the person first. `outcome` turns what came back into the
    /// result; `None` is a bridge that closed without an answer.
    Ask {
        questions: Vec<UserInputQuestion>,
        outcome: Box<dyn FnOnce(Option<Vec<UserInputAnswer>>) -> Value + Send>,
    },
}

/// Answer a `cursor/*` request of a Cursor run, whose subagents are
/// `subagents`. `None` for any other run or method, which the caller handles
/// as it would have.
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_request(
    client: &RpcClient,
    id: &Value,
    method: &str,
    params: &Value,
    request_input: &Arc<RequestInputFn>,
    questions: &mut PendingQuestions,
    subagents: Option<&mut CursorSubagents>,
    access: AccessMode,
    agent_name: &str,
) -> Option<Vec<AgentEvent>> {
    let state = questions.cursor.as_mut()?;
    let Handled { events, reply } = handle(state, subagents, method, params, access, agent_name)?;
    match reply {
        Reply::Now(result) => {
            tracing::info!(
                target: "zeron_harness::acp",
                method,
                outcome = result["outcome"]["outcome"].as_str().unwrap_or("ok"),
                "cursor extension request"
            );
            client.respond(id, result);
        }
        // Waits in a subtask so the message loop keeps flowing; a stop or
        // interrupt answers it `cancelled` (`PendingQuestions::cancel_all`).
        Reply::Ask {
            questions: asked,
            outcome,
        } => {
            tracing::info!(
                target: "zeron_harness::acp",
                method,
                outcome = "asking-user",
                "cursor extension request"
            );
            let request_input = Arc::clone(request_input);
            questions.spawn(client.clone(), id.clone(), async move {
                outcome((request_input)(asked).await.ok())
            });
        }
    }
    Some(events)
}

fn handle(
    state: &mut State,
    mut subagents: Option<&mut CursorSubagents>,
    method: &str,
    params: &Value,
    access: AccessMode,
    agent_name: &str,
) -> Option<Handled> {
    let told = |events| Handled {
        events,
        reply: Reply::Now(json!({})),
    };
    // The requests name a tool call and no session: a subagent's is known
    // by the call.
    let owner = subagents
        .as_deref()
        .and_then(|subagents| subagents.owner(text(params, "toolCallId")))
        .map(str::to_owned);
    let owner = owner.as_deref();
    let mut handled = match method {
        ASK_QUESTION => ask_question(params),
        CREATE_PLAN => create_plan(state.of(owner), params, access, agent_name),
        UPDATE_TODOS => told(update_todos(state.of(owner), params)),
        TASK => told(task(params, subagents.as_deref_mut())),
        GENERATE_IMAGE => told(generate_image(params)),
        _ => return None,
    };
    if let (Some(owner), Some(subagents)) = (owner, subagents) {
        handled.events = subagents.attributed(owner, handled.events);
    }
    Some(handled)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn outcome(kind: &str) -> Value {
    json!({ "outcome": { "outcome": kind } })
}

// ---- cursor/ask_question ---------------------------------------------------

/// One question as Zeron asks it, with what answers it on the wire: its id
/// and each option's label and id (the person picks labels, Cursor reads
/// option ids).
struct Asked {
    wire_id: String,
    question: UserInputQuestion,
    choices: Vec<(String, String)>,
}

fn ask_question(params: &Value) -> Handled {
    let asked = questions_asked(params);
    if asked.is_empty() {
        return Handled {
            events: Vec::new(),
            reply: Reply::Now(json!({
                "outcome": { "outcome": "skipped", "reason": "The request carried no questions." }
            })),
        };
    }
    Handled {
        events: Vec::new(),
        reply: Reply::Ask {
            questions: asked.iter().map(|a| a.question.clone()).collect(),
            outcome: Box::new(move |answers| answer_outcome(&asked, answers)),
        },
    }
}

fn questions_asked(params: &Value) -> Vec<Asked> {
    let header = match text(params, "title").trim() {
        "" => "Agent question",
        title => title,
    };
    list(params, "questions")
        .iter()
        .filter_map(|q| {
            let wire_id = q.get("id").and_then(Value::as_str)?.to_owned();
            let choices: Vec<(String, String)> = list(q, "options")
                .iter()
                .filter_map(|o| {
                    let id = o.get("id").and_then(Value::as_str)?;
                    let label = match text(o, "label") {
                        "" => id,
                        label => label,
                    };
                    Some((label.to_owned(), id.to_owned()))
                })
                .collect();
            Some(Asked {
                wire_id,
                question: UserInputQuestion {
                    // Cursor's ids ("q1") repeat from one call to the next.
                    id: uuid::Uuid::new_v4().to_string(),
                    header: header.to_owned(),
                    question: match text(q, "prompt") {
                        "" => "The agent needs your input.".to_owned(),
                        prompt => prompt.to_owned(),
                    },
                    options: choices.iter().map(|(label, _)| label.clone()).collect(),
                    multi_select: q.get("allowMultiple").and_then(Value::as_bool) == Some(true),
                    prefill: None,
                    multiline: false,
                    note: None,
                },
                choices,
            })
        })
        .collect()
}

/// The result for what the person answered. Labels on offer select their
/// options; anything else is the person's own words, which `answered` has no
/// field for, so the whole answer goes back as a skip whose reason says it.
/// Nothing picked or said is a plain skip, and a closed bridge `cancelled`.
fn answer_outcome(asked: &[Asked], answers: Option<Vec<UserInputAnswer>>) -> Value {
    let Some(answers) = answers else {
        return outcome("cancelled");
    };
    let mut selected = Vec::new();
    let mut said = Vec::new();
    let mut own_words = false;
    for asked in asked {
        let labels = answers
            .iter()
            .find(|a| a.question_id == asked.question.id)
            .map(|a| a.labels.as_slice())
            .unwrap_or_default();
        let mut ids: Vec<&str> = Vec::new();
        let mut parts: Vec<&str> = Vec::new();
        for label in labels.iter().map(|l| l.trim()).filter(|l| !l.is_empty()) {
            match asked.choices.iter().find(|(offered, _)| offered == label) {
                Some((_, id)) => {
                    if !ids.contains(&id.as_str()) {
                        ids.push(id);
                    }
                }
                None => own_words = true,
            }
            parts.push(label);
        }
        if !asked.question.multi_select {
            ids.truncate(1);
        }
        if !parts.is_empty() {
            said.push(format!(
                "- {}: {}",
                asked.question.question,
                parts.join("; ")
            ));
        }
        if !ids.is_empty() {
            selected.push(json!({ "questionId": asked.wire_id, "selectedOptionIds": ids }));
        }
    }
    if own_words {
        let reason: String = format!(
            "The user answered in their own words instead of picking from the options:\n{}",
            said.join("\n")
        )
        .chars()
        .take(REASON_MAX)
        .collect();
        json!({ "outcome": { "outcome": "skipped", "reason": reason } })
    } else if selected.is_empty() {
        outcome("skipped")
    } else {
        json!({ "outcome": { "outcome": "answered", "answers": selected } })
    }
}

// ---- cursor/create_plan ----------------------------------------------------

/// The plan reaches the transcript whatever the answer: its write-up on the
/// tool's own chip (the Plan view reads a plan tool's `plan` input) and its
/// steps on the live plan chip. Full access accepts it unasked, as every
/// driver's plan hand-off does; any other mode asks the person.
fn create_plan(state: &mut State, params: &Value, access: AccessMode, agent_name: &str) -> Handled {
    let name = text(params, "name").trim();
    let mut events = Vec::new();
    if !text(params, "plan").trim().is_empty() {
        let tool_call_id = text(params, "toolCallId");
        let id = if tool_call_id.is_empty() {
            PLAN_CHIP
        } else {
            tool_call_id
        };
        let title = if name.is_empty() {
            "Create Plan".to_owned()
        } else {
            format!("Create Plan: {name}")
        };
        let mut input = json!({ "_toolName": "createPlan", "plan": text(params, "plan") });
        for key in ["name", "overview"] {
            if let Some(value) = params.get(key).filter(|v| v.is_string()) {
                input[key] = value.clone();
            }
        }
        events.push(AgentEvent::ToolCall {
            id: id.to_owned(),
            call: typed_call(&json!({ "title": title, "kind": "other", "rawInput": input })),
        });
        // The CLI closes the chip it opened; one of ours is closed here.
        if tool_call_id.is_empty() {
            events.push(closed(id, Vec::new()));
        }
    }
    let mut todos = wire_todos(list(params, "todos"));
    if todos.is_empty() {
        todos = list(params, "phases")
            .iter()
            .flat_map(|phase| wire_todos(list(phase, "todos")))
            .collect();
    }
    if !todos.is_empty() {
        state.todos = todos;
        events.extend(todo_chip(LIVE_PLAN_TOOL_ID, &state.todos));
    }
    let reply = if access.is_full_access() {
        Reply::Now(outcome("accepted"))
    } else {
        // (No backticks: the approval card reads a backticked span as a command.)
        let name = name.replace('`', "'");
        let question = approval::question(
            "Approve plan",
            if name.is_empty() {
                format!("{agent_name} wants to go ahead with its plan. Allow it?")
            } else {
                format!(
                    "{agent_name} wants to go ahead with its plan \u{201c}{name}\u{201d}. Allow it?"
                )
            },
        );
        Reply::Ask {
            questions: vec![question.clone()],
            outcome: Box::new(move |answers| plan_outcome(&question, answers)),
        }
    };
    Handled { events, reply }
}

/// Yes accepts. No rejects, and so does anything typed instead, which goes
/// back as the reason so the agent can revise. Closed unanswered is
/// `cancelled`.
fn plan_outcome(question: &UserInputQuestion, answers: Option<Vec<UserInputAnswer>>) -> Value {
    let answers = answers.unwrap_or_default();
    if approval::approved(question, &answers) {
        return outcome("accepted");
    }
    let said = answers
        .iter()
        .filter(|a| a.question_id == question.id)
        .flat_map(|a| a.labels.iter())
        .map(|l| l.trim())
        .find(|l| !l.is_empty());
    match said {
        None => outcome("cancelled"),
        Some(no) if no.eq_ignore_ascii_case(approval::DENY) => json!({
            "outcome": { "outcome": "rejected", "reason": "The user did not approve the plan." }
        }),
        Some(feedback) => {
            let reason: String = feedback.chars().take(REASON_MAX).collect();
            json!({ "outcome": { "outcome": "rejected", "reason": reason } })
        }
    }
}

// ---- cursor/update_todos ---------------------------------------------------

fn wire_todos(todos: &[Value]) -> Vec<Todo> {
    todos
        .iter()
        .filter(|todo| todo.is_object())
        .map(|todo| Todo {
            id: text(todo, "id").to_owned(),
            content: text(todo, "content").to_owned(),
            status: text(todo, "status").to_owned(),
        })
        .collect()
}

/// The whole list as a checklist on the tool's own chip, the way the SDK
/// driver shows `updateTodos`. A merge changes the items it names (by id; a
/// status-only change keeps the text) and adds the ones it doesn't know.
fn update_todos(state: &mut State, params: &Value) -> Vec<AgentEvent> {
    let incoming = wire_todos(list(params, "todos"));
    if params.get("merge").and_then(Value::as_bool) == Some(true) {
        for todo in incoming {
            let known = state
                .todos
                .iter_mut()
                .find(|known| !todo.id.is_empty() && known.id == todo.id);
            match known {
                Some(known) => {
                    if !todo.content.is_empty() {
                        known.content = todo.content;
                    }
                    known.status = todo.status;
                }
                None => state.todos.push(todo),
            }
        }
    } else {
        state.todos = incoming;
    }
    let id = match text(params, "toolCallId") {
        "" => TODOS_CHIP,
        id => id,
    };
    todo_chip(id, &state.todos)
}

/// A checklist chip, opened and closed: the tool behind it has finished. A
/// cancelled item is neither to do nor done, so it is left out, and a list
/// with nothing to show adds no chip.
fn todo_chip(id: &str, todos: &[Todo]) -> Vec<AgentEvent> {
    let items: Vec<TodoItem> = todos
        .iter()
        .filter(|todo| todo.status != "cancelled" && !todo.content.trim().is_empty())
        .map(|todo| TodoItem::new(todo.content.trim(), TodoStatus::parse(&todo.status)))
        .collect();
    if items.is_empty() {
        return Vec::new();
    }
    vec![
        AgentEvent::ToolCall {
            id: id.to_owned(),
            call: ToolCall::Todo { items },
        },
        closed(id, Vec::new()),
    ]
}

fn closed(id: &str, image_payloads: Vec<ToolResultImage>) -> AgentEvent {
    AgentEvent::ToolResult {
        id: id.to_owned(),
        is_error: false,
        output: None,
        diff: None,
        preview_paths: Vec::new(),
        image_payloads,
        exit_code: None,
    }
}

// ---- cursor/task -----------------------------------------------------------

/// A finished subagent task: its chip, named as the `tool_call` named it,
/// now with what only this call says (the model, the agent's id, how long it
/// ran), and closed.
///
/// A task whose subagent streamed its transcript is that subagent's spawn
/// chip, and stays it: the chip is the one `subagents` keeps, with what
/// this call adds. Its result is the task's own, which says how it ended.
fn task(params: &Value, subagents: Option<&mut CursorSubagents>) -> Vec<AgentEvent> {
    let id = text(params, "toolCallId");
    if id.is_empty() {
        return Vec::new();
    }
    let description = text(params, "description").trim();
    let mut input = json!({ "_toolName": "task" });
    for key in ["description", "prompt", "model", "agentId"] {
        if let Some(value) = params
            .get(key)
            .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
        {
            input[key] = value.clone();
        }
    }
    // A built-in type is its name; a custom one is `{custom: name}`.
    let subagent_type = params.get("subagentType");
    let kind = subagent_type
        .and_then(Value::as_str)
        .or_else(|| {
            subagent_type
                .and_then(|t| t.get("custom"))
                .and_then(Value::as_str)
        })
        .filter(|kind| !kind.is_empty());
    if let Some(kind) = kind {
        input["subagentType"] = json!(kind);
    }
    if let Some(duration) = params.get("durationMs").filter(|v| v.is_number()) {
        input["durationMs"] = duration.clone();
    }
    let mut said = Map::new();
    for key in ["model", "agentId", "durationMs"] {
        if let Some(value) = input.get(key) {
            said.insert(key.to_owned(), value.clone());
        }
    }
    // (The CLI's word for a task that named no type is not one.)
    if let Some(kind) = kind.filter(|kind| *kind != "unspecified") {
        said.insert("subagent_type".to_owned(), json!(kind));
    }
    if let Some(chip) = subagents.and_then(|subagents| subagents.finished_task(id, said)) {
        return vec![AgentEvent::ToolCall {
            id: id.to_owned(),
            call: chip,
        }];
    }
    let title = format!(
        "Task: {}",
        if description.is_empty() {
            "Subagent task"
        } else {
            description
        }
    );
    vec![
        AgentEvent::ToolCall {
            id: id.to_owned(),
            call: typed_call(&json!({ "title": title, "kind": "other", "rawInput": input })),
        },
        closed(id, Vec::new()),
    ]
}

// ---- cursor/generate_image -------------------------------------------------

/// A generated image: the file's bytes ride the tool's result, which the
/// engine stores as the chip's preview. Only this call names the file; the
/// `tool_call` carries the description alone. No file, or one that is not a
/// picture Zeron shows, adds nothing.
fn generate_image(params: &Value) -> Vec<AgentEvent> {
    let id = text(params, "toolCallId");
    let path = text(params, "filePath");
    if id.is_empty() {
        return Vec::new();
    }
    let Some(image) = read_image(std::path::Path::new(path)) else {
        return Vec::new();
    };
    let description = text(params, "description");
    // The CLI's own title, so the chip keeps its name.
    let title = if description.is_empty() {
        "Generate Image".to_owned()
    } else {
        format!(
            "Generate Image: {}...",
            description.chars().take(50).collect::<String>()
        )
    };
    let input =
        json!({ "_toolName": "generateImage", "description": description, "filePath": path });
    vec![
        AgentEvent::ToolCall {
            id: id.to_owned(),
            call: typed_call(&json!({ "title": title, "kind": "other", "rawInput": input })),
        },
        closed(id, vec![image]),
    ]
}

/// The picture at `path`, when it is one: an absolute path to a PNG, JPEG,
/// WebP or GIF file no larger than Zeron shows.
fn read_image(path: &std::path::Path) -> Option<ToolResultImage> {
    use std::io::Read;
    if !path.is_absolute() {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > IMAGE_MAX_BYTES as u64 {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(IMAGE_MAX_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > IMAGE_MAX_BYTES || !is_raster(&bytes) {
        return None;
    }
    Some(ToolResultImage {
        name: path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("generated.png")
            .to_owned(),
        data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
    })
}

fn is_raster(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(b"\xff\xd8\xff")
        || (bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"))
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(state: &mut State, method: &str, params: Value, access: AccessMode) -> Handled {
        handle(state, None, method, &params, access, "Cursor").expect("a cursor extension method")
    }

    fn full(method: &str, params: Value) -> Handled {
        run(
            &mut State::default(),
            method,
            params,
            AccessMode::FullAccess,
        )
    }

    fn now(reply: Reply) -> Value {
        match reply {
            Reply::Now(value) => value,
            Reply::Ask { .. } => panic!("expected an immediate reply"),
        }
    }

    type Outcome = Box<dyn FnOnce(Option<Vec<UserInputAnswer>>) -> Value + Send>;

    fn asking(reply: Reply) -> (Vec<UserInputQuestion>, Outcome) {
        match reply {
            Reply::Ask { questions, outcome } => (questions, outcome),
            Reply::Now(value) => panic!("expected a question, got {value}"),
        }
    }

    fn answer(question: &UserInputQuestion, labels: &[&str]) -> UserInputAnswer {
        UserInputAnswer {
            question_id: question.id.clone(),
            labels: labels.iter().map(|l| (*l).to_owned()).collect(),
        }
    }

    fn two_questions() -> Value {
        json!({
            "toolCallId": "call_1",
            "title": "Need input",
            "questions": [
                {
                    "id": "q1",
                    "prompt": "Which mode?",
                    "options": [
                        { "id": "agent", "label": "Agent" },
                        { "id": "plan", "label": "Plan" },
                    ],
                    "allowMultiple": false,
                },
                {
                    "id": "q2",
                    "prompt": "Which targets?",
                    "options": [
                        { "id": "ios", "label": "iOS" },
                        { "id": "mac", "label": "macOS" },
                    ],
                    "allowMultiple": true,
                },
            ],
        })
    }

    fn todo_items(event: &AgentEvent) -> Vec<(String, TodoStatus)> {
        match event {
            AgentEvent::ToolCall {
                call: ToolCall::Todo { items },
                ..
            } => items
                .iter()
                .map(|item| (item.text.clone(), item.status()))
                .collect(),
            other => panic!("expected a todo chip, got {other:?}"),
        }
    }

    fn chip_ids(events: &[AgentEvent]) -> Vec<(&'static str, &str)> {
        events
            .iter()
            .map(|event| match event {
                AgentEvent::ToolCall { id, .. } => ("call", id.as_str()),
                AgentEvent::ToolResult { id, .. } => ("result", id.as_str()),
                other => panic!("unexpected event {other:?}"),
            })
            .collect()
    }

    #[test]
    fn questions_are_asked_by_label_and_answered_by_option_id() {
        let handled = full(ASK_QUESTION, two_questions());
        assert!(handled.events.is_empty());
        let (questions, outcome) = asking(handled.reply);
        assert_eq!(questions.len(), 2);
        assert_eq!(questions[0].header, "Need input");
        assert_eq!(questions[0].question, "Which mode?");
        assert_eq!(questions[0].options, ["Agent", "Plan"]);
        assert!(!questions[0].multi_select);
        assert!(questions[1].multi_select);
        // Cursor's ids repeat from call to call; Zeron's must not.
        assert_ne!(questions[0].id, "q1");
        assert_ne!(questions[0].id, questions[1].id);
        assert_eq!(
            outcome(Some(vec![
                answer(&questions[0], &["Plan"]),
                answer(&questions[1], &["iOS", "macOS"]),
            ])),
            json!({ "outcome": { "outcome": "answered", "answers": [
                { "questionId": "q1", "selectedOptionIds": ["plan"] },
                { "questionId": "q2", "selectedOptionIds": ["ios", "mac"] },
            ] } })
        );
    }

    #[test]
    fn a_single_select_question_takes_one_option_and_an_unanswered_one_is_left_out() {
        let (questions, outcome) = asking(full(ASK_QUESTION, two_questions()).reply);
        assert_eq!(
            outcome(Some(vec![answer(
                &questions[0],
                &["Agent", "Plan", "Agent"]
            )])),
            json!({ "outcome": { "outcome": "answered", "answers": [
                { "questionId": "q1", "selectedOptionIds": ["agent"] },
            ] } })
        );
    }

    #[test]
    fn an_answer_in_the_persons_own_words_goes_back_as_the_skip_reason() {
        let (questions, outcome) = asking(full(ASK_QUESTION, two_questions()).reply);
        let reply = outcome(Some(vec![
            answer(&questions[0], &["  Neither, use ask mode  "]),
            answer(&questions[1], &["iOS"]),
        ]));
        assert_eq!(reply["outcome"]["outcome"], "skipped");
        assert_eq!(
            reply["outcome"]["reason"],
            "The user answered in their own words instead of picking from the options:\n\
             - Which mode?: Neither, use ask mode\n\
             - Which targets?: iOS"
        );
        assert!(reply["outcome"].get("answers").is_none());
    }

    #[test]
    fn a_question_with_no_options_is_still_asked() {
        let handled = full(
            ASK_QUESTION,
            json!({ "questions": [{ "id": "q1", "prompt": "Which branch?", "options": [] }] }),
        );
        let (questions, outcome) = asking(handled.reply);
        assert_eq!(questions[0].header, "Agent question");
        assert!(questions[0].options.is_empty());
        let reply = outcome(Some(vec![answer(&questions[0], &["main"])]));
        assert_eq!(reply["outcome"]["outcome"], "skipped");
        assert!(
            reply["outcome"]["reason"]
                .as_str()
                .unwrap()
                .ends_with("- Which branch?: main")
        );
    }

    #[test]
    fn nothing_answered_is_a_skip_and_a_closed_bridge_is_cancelled() {
        let ask = || asking(full(ASK_QUESTION, two_questions()).reply);
        let (_, outcome) = ask();
        assert_eq!(
            outcome(Some(Vec::new())),
            json!({ "outcome": { "outcome": "skipped" } })
        );
        let (questions, outcome) = ask();
        assert_eq!(
            outcome(Some(vec![answer(&questions[0], &["", "  "])])),
            json!({ "outcome": { "outcome": "skipped" } })
        );
        let (_, outcome) = ask();
        assert_eq!(
            outcome(None),
            json!({ "outcome": { "outcome": "cancelled" } })
        );
    }

    #[test]
    fn a_request_with_no_questions_is_skipped_at_once() {
        for params in [
            json!({}),
            json!({ "questions": [] }),
            json!({ "questions": [{ "prompt": "no id" }] }),
        ] {
            let reply = now(full(ASK_QUESTION, params).reply);
            assert_eq!(reply["outcome"]["outcome"], "skipped");
        }
    }

    fn plan() -> Value {
        json!({
            "toolCallId": "call_plan",
            "name": "Auth rework",
            "overview": "Swap the session store",
            "plan": "# Auth rework\n\n1. Move sessions.",
            "todos": [
                { "id": "a", "content": "Move sessions", "status": "in_progress" },
                { "id": "b", "content": "Delete the old store", "status": "pending" },
            ],
            "isProject": false,
        })
    }

    #[test]
    fn a_plan_is_shown_and_accepted_unasked_in_full_access() {
        let mut state = State::default();
        let handled = run(&mut state, CREATE_PLAN, plan(), AccessMode::FullAccess);
        assert_eq!(
            now(handled.reply),
            json!({ "outcome": { "outcome": "accepted" } })
        );
        // The write-up refreshes the tool's own chip, which the CLI closes;
        // the steps land on the live plan chip.
        assert_eq!(
            chip_ids(&handled.events),
            [
                ("call", "call_plan"),
                ("call", LIVE_PLAN_TOOL_ID),
                ("result", LIVE_PLAN_TOOL_ID)
            ]
        );
        let AgentEvent::ToolCall { call, .. } = &handled.events[0] else {
            unreachable!()
        };
        assert_eq!(
            call,
            &ToolCall::Unknown {
                name: "Create Plan: Auth rework".into(),
                input: Some(json!({
                    "_toolName": "createPlan",
                    "name": "Auth rework",
                    "overview": "Swap the session store",
                    "plan": "# Auth rework\n\n1. Move sessions.",
                })),
            }
        );
        assert_eq!(
            zeron_proto::plan::plan_markdown(call),
            Some("# Auth rework\n\n1. Move sessions."),
            "the Plan view finds the write-up"
        );
        assert_eq!(
            todo_items(&handled.events[1]),
            [
                ("Move sessions".to_owned(), TodoStatus::InProgress),
                ("Delete the old store".to_owned(), TodoStatus::Pending),
            ]
        );
    }

    #[test]
    fn a_plans_phases_are_its_steps_when_it_has_no_top_level_todos() {
        let mut params = plan();
        params["todos"] = json!([]);
        params["phases"] = json!([
            { "name": "One", "todos": [{ "id": "a", "content": "First", "status": "completed" }] },
            { "name": "Two", "todos": [{ "id": "b", "content": "Second", "status": "pending" }] },
        ]);
        let handled = full(CREATE_PLAN, params);
        assert_eq!(
            todo_items(&handled.events[1]),
            [
                ("First".to_owned(), TodoStatus::Completed),
                ("Second".to_owned(), TodoStatus::Pending),
            ]
        );
    }

    #[test]
    fn a_plan_with_no_tool_call_gets_a_chip_of_its_own_and_a_bare_one_adds_nothing() {
        let mut params = plan();
        params.as_object_mut().unwrap().remove("toolCallId");
        params["todos"] = json!([]);
        let handled = full(CREATE_PLAN, params);
        assert_eq!(
            chip_ids(&handled.events),
            [("call", PLAN_CHIP), ("result", PLAN_CHIP)]
        );

        let handled = full(
            CREATE_PLAN,
            json!({ "toolCallId": "c", "plan": "  ", "todos": [] }),
        );
        assert!(handled.events.is_empty());
        assert_eq!(
            now(handled.reply),
            json!({ "outcome": { "outcome": "accepted" } })
        );
    }

    #[test]
    fn a_plan_is_asked_about_outside_full_access() {
        let ask = || {
            let handled = run(
                &mut State::default(),
                CREATE_PLAN,
                plan(),
                AccessMode::Supervised,
            );
            assert_eq!(handled.events.len(), 3, "shown before it is decided");
            asking(handled.reply)
        };
        let (questions, outcome) = ask();
        assert_eq!(questions.len(), 1);
        assert_eq!(questions[0].header, "Approve plan");
        assert_eq!(
            questions[0].question,
            "Cursor wants to go ahead with its plan \u{201c}Auth rework\u{201d}. Allow it?"
        );
        assert_eq!(questions[0].options, ["Yes", "No"]);
        assert_eq!(
            outcome(Some(vec![answer(&questions[0], &["Yes"])])),
            json!({ "outcome": { "outcome": "accepted" } })
        );

        let (questions, outcome) = ask();
        assert_eq!(
            outcome(Some(vec![answer(&questions[0], &["No"])])),
            json!({ "outcome": { "outcome": "rejected", "reason": "The user did not approve the plan." } })
        );
        let (questions, outcome) = ask();
        assert_eq!(
            outcome(Some(vec![answer(
                &questions[0],
                &["Keep the old store for now"]
            )])),
            json!({ "outcome": { "outcome": "rejected", "reason": "Keep the old store for now" } })
        );
        for unanswered in [Some(Vec::new()), None] {
            let (_, outcome) = ask();
            assert_eq!(
                outcome(unanswered),
                json!({ "outcome": { "outcome": "cancelled" } })
            );
        }
    }

    #[test]
    fn todo_updates_replace_or_merge_into_the_runs_list() {
        let mut state = State::default();
        let mut update = |params: Value| {
            let handled = run(&mut state, UPDATE_TODOS, params, AccessMode::FullAccess);
            assert_eq!(now(handled.reply), json!({}));
            handled.events
        };
        let events = update(json!({
            "toolCallId": "t1",
            "merge": false,
            "todos": [
                { "id": "1", "content": "Set up project", "status": "completed" },
                { "id": "2", "content": "Add auth", "status": "in_progress" },
                { "id": "3", "content": "Write docs", "status": "pending" },
            ],
        }));
        assert_eq!(chip_ids(&events), [("call", "t1"), ("result", "t1")]);
        assert_eq!(todo_items(&events[0]).len(), 3);

        // A merge names only what changed: a status with no text, a new
        // item, and one cancelled (which leaves the list).
        let events = update(json!({
            "toolCallId": "t2",
            "merge": true,
            "todos": [
                { "id": "2", "content": "", "status": "completed" },
                { "id": "3", "content": "Write docs", "status": "cancelled" },
                { "id": "4", "content": "Ship", "status": "in_progress" },
            ],
        }));
        assert_eq!(chip_ids(&events), [("call", "t2"), ("result", "t2")]);
        assert_eq!(
            todo_items(&events[0]),
            [
                ("Set up project".to_owned(), TodoStatus::Completed),
                ("Add auth".to_owned(), TodoStatus::Completed),
                ("Ship".to_owned(), TodoStatus::InProgress),
            ]
        );

        // Without merge the list is replaced; without a tool call it has a
        // chip of its own.
        let events =
            update(json!({ "todos": [{ "id": "9", "content": "Only", "status": "pending" }] }));
        assert_eq!(
            chip_ids(&events),
            [("call", TODOS_CHIP), ("result", TODOS_CHIP)]
        );
        assert_eq!(
            todo_items(&events[0]),
            [("Only".to_owned(), TodoStatus::Pending)]
        );
        assert!(update(json!({ "toolCallId": "t4", "todos": [] })).is_empty());
    }

    #[test]
    fn a_plans_todos_are_what_later_merges_change() {
        let mut state = State::default();
        run(&mut state, CREATE_PLAN, plan(), AccessMode::FullAccess);
        let handled = run(
            &mut state,
            UPDATE_TODOS,
            json!({ "toolCallId": "t1", "merge": true, "todos": [{ "id": "a", "content": "", "status": "completed" }] }),
            AccessMode::FullAccess,
        );
        assert_eq!(
            todo_items(&handled.events[0]),
            [
                ("Move sessions".to_owned(), TodoStatus::Completed),
                ("Delete the old store".to_owned(), TodoStatus::Pending),
            ]
        );
    }

    #[test]
    fn a_finished_task_refreshes_and_closes_its_chip() {
        let handled = full(
            TASK,
            json!({
                "toolCallId": "task_1",
                "description": "Scan crates",
                "prompt": "List every crate",
                "subagentType": { "custom": "reviewer" },
                "model": "composer-2.5",
                "agentId": "agent-7",
                "durationMs": 1234,
            }),
        );
        assert_eq!(now(handled.reply), json!({}));
        assert_eq!(
            chip_ids(&handled.events),
            [("call", "task_1"), ("result", "task_1")]
        );
        let AgentEvent::ToolCall { call, .. } = &handled.events[0] else {
            unreachable!()
        };
        // Named as `normalize` names the `tool_call`, so the chip keeps its name.
        let opened = typed_call(&json!({
            "title": "Task: Scan crates",
            "kind": "other",
            "rawInput": { "_toolName": "task", "description": "Scan crates" },
        }));
        let (ToolCall::Unknown { name, input }, ToolCall::Unknown { name: opened, .. }) =
            (call, &opened)
        else {
            panic!("{call:?}");
        };
        assert_eq!(name, opened);
        assert_eq!(
            input.as_ref().unwrap(),
            &json!({
                "_toolName": "task",
                "description": "Scan crates",
                "prompt": "List every crate",
                "subagentType": "reviewer",
                "model": "composer-2.5",
                "agentId": "agent-7",
                "durationMs": 1234,
            })
        );

        let builtin = full(
            TASK,
            json!({ "toolCallId": "t", "description": "", "prompt": "", "subagentType": "explore" }),
        );
        let AgentEvent::ToolCall {
            call: ToolCall::Unknown { input, .. },
            ..
        } = &builtin.events[0]
        else {
            unreachable!()
        };
        assert_eq!(
            input.as_ref().unwrap(),
            &json!({ "_toolName": "task", "subagentType": "explore" })
        );
        // No tool call to land on: answered, nothing shown.
        let orphan = full(TASK, json!({ "description": "x" }));
        assert!(orphan.events.is_empty());
        assert_eq!(now(orphan.reply), json!({}));
    }

    /// A tracker whose run (`parent`) made task call `task_1`, which
    /// started subagent `child-1`.
    fn with_subagent() -> CursorSubagents {
        let mut subagents = CursorSubagents::new("parent".into());
        let mut update = |update: Value| {
            subagents.map(
                "session/update",
                &json!({ "sessionId": "parent", "update": update }),
            );
        };
        update(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "task_1",
            "title": "Task: Scan crates",
            "kind": "other",
            "status": "pending",
            "rawInput": { "_toolName": "task", "description": "Scan crates", "prompt": "List every crate" },
        }));
        update(json!({
            "sessionUpdate": "subagent_spawned",
            "subagentSessionId": "child-1",
            "name": "explore",
            "task": "List every crate",
            "_meta": { "cursor": { "toolCallId": "task_1", "agentId": "child-1", "model": "composer-2.5" } },
        }));
        subagents
    }

    fn subagent_call(subagents: &mut CursorSubagents, id: &str, raw_input: Value) {
        subagents.map(
            "session/update",
            &json!({ "sessionId": "child-1", "update": {
                "sessionUpdate": "tool_call",
                "toolCallId": id,
                "title": "A tool",
                "kind": "other",
                "status": "pending",
                "rawInput": raw_input,
            } }),
        );
    }

    fn under<'a>(parent: &str, event: &'a AgentEvent) -> &'a AgentEvent {
        match event {
            AgentEvent::Subagent {
                parent_tool_use_id,
                event,
            } if parent_tool_use_id == parent => event,
            other => panic!("expected an event under {parent}, got {other:?}"),
        }
    }

    #[test]
    fn a_finished_task_that_started_a_subagent_stays_its_spawn_chip() {
        let mut subagents = with_subagent();
        let handled = handle(
            &mut State::default(),
            Some(&mut subagents),
            TASK,
            &json!({
                "toolCallId": "task_1",
                "description": "Scan crates",
                "prompt": "List every crate",
                "subagentType": "unspecified",
                "model": "the-model-asked-for",
                "agentId": "child-1",
                "durationMs": 1234,
            }),
            AccessMode::FullAccess,
            "Cursor",
        )
        .unwrap();
        assert_eq!(now(handled.reply), json!({}));
        // The chip alone: the task's own result says how it ended.
        let [AgentEvent::ToolCall { id, call }] = handled.events.as_slice() else {
            panic!("{:?}", handled.events);
        };
        assert_eq!(id, "task_1");
        assert!(call.is_subagent_spawn(), "{call:?}");
        assert!(matches!(call, ToolCall::Unknown { name, .. } if name == "Agent: Scan crates"));
        assert_eq!(call.subagent_model(), Some("composer-2.5"));
        let ToolCall::Unknown {
            input: Some(input), ..
        } = call
        else {
            unreachable!()
        };
        assert_eq!(input["subagent_type"], "explore");
        assert_eq!(input["agentId"], "child-1");
        assert_eq!(input["durationMs"], 1234);

        // A task no subagent was announced for is the plain chip, closed,
        // with or without subagents to ask.
        let plain = handle(
            &mut State::default(),
            Some(&mut subagents),
            TASK,
            &json!({ "toolCallId": "task_2", "description": "Count files" }),
            AccessMode::FullAccess,
            "Cursor",
        )
        .unwrap();
        assert_eq!(
            chip_ids(&plain.events),
            [("call", "task_2"), ("result", "task_2")]
        );
        assert!(matches!(
            &plain.events[0],
            AgentEvent::ToolCall { call: ToolCall::Unknown { name, .. }, .. }
                if name == "Task: Count files"
        ));
    }

    #[test]
    fn a_subagents_requests_land_in_its_transcript_and_on_its_own_todo_list() {
        let mut subagents = with_subagent();
        let mut state = State::default();
        let mut update = |subagents: &mut CursorSubagents, params: Value| {
            handle(
                &mut state,
                Some(subagents),
                UPDATE_TODOS,
                &params,
                AccessMode::FullAccess,
                "Cursor",
            )
            .unwrap()
            .events
        };
        let todo = |id: &str, content: &str, status: &str| json!({ "id": id, "content": content, "status": status });

        let events = update(
            &mut subagents,
            json!({ "toolCallId": "todo_p", "merge": false, "todos": [todo("1", "Parent plans", "pending")] }),
        );
        assert_eq!(
            chip_ids(&events),
            [("call", "todo_p"), ("result", "todo_p")]
        );

        // The subagent's list is its own: ids repeat from one to the next.
        subagent_call(
            &mut subagents,
            "todo_c",
            json!({ "_toolName": "updateTodos" }),
        );
        let events = update(
            &mut subagents,
            json!({ "toolCallId": "todo_c", "merge": true, "todos": [todo("1", "Child sweeps", "in_progress")] }),
        );
        assert_eq!(events.len(), 2);
        assert_eq!(
            todo_items(under("task_1", &events[0])),
            [("Child sweeps".to_owned(), TodoStatus::InProgress)]
        );
        assert!(matches!(
            under("task_1", &events[1]),
            AgentEvent::ToolResult { id, .. } if id == "todo_c"
        ));

        let events = update(
            &mut subagents,
            json!({ "toolCallId": "todo_p2", "merge": true, "todos": [todo("1", "", "completed")] }),
        );
        assert_eq!(
            todo_items(&events[0]),
            [("Parent plans".to_owned(), TodoStatus::Completed)]
        );

        // A subagent's own task call is a chip of its transcript too.
        subagent_call(
            &mut subagents,
            "task_c",
            json!({ "_toolName": "task", "description": "Dig" }),
        );
        let handled = handle(
            &mut State::default(),
            Some(&mut subagents),
            TASK,
            &json!({ "toolCallId": "task_c", "description": "Dig" }),
            AccessMode::FullAccess,
            "Cursor",
        )
        .unwrap();
        assert!(matches!(
            under("task_1", &handled.events[0]),
            AgentEvent::ToolCall { id, call: ToolCall::Unknown { name, .. } }
                if id == "task_c" && name == "Task: Dig"
        ));
        assert!(matches!(
            under("task_1", &handled.events[1]),
            AgentEvent::ToolResult { id, .. } if id == "task_c"
        ));
    }

    #[test]
    fn a_generated_image_rides_its_tools_result() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("cat.png");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\nfixture").unwrap();
        let handled = full(
            GENERATE_IMAGE,
            json!({ "toolCallId": "img_1", "description": "A cat", "filePath": png }),
        );
        assert_eq!(now(handled.reply), json!({}));
        assert_eq!(
            chip_ids(&handled.events),
            [("call", "img_1"), ("result", "img_1")]
        );
        assert!(matches!(
            &handled.events[0],
            AgentEvent::ToolCall { call: ToolCall::Unknown { name, .. }, .. }
                if name == "Generate Image: A cat..."
        ));
        let AgentEvent::ToolResult {
            is_error,
            image_payloads,
            ..
        } = &handled.events[1]
        else {
            unreachable!()
        };
        assert!(!is_error);
        assert_eq!(image_payloads.len(), 1);
        assert_eq!(image_payloads[0].name, "cat.png");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&image_payloads[0].data_base64)
                .unwrap(),
            b"\x89PNG\r\n\x1a\nfixture"
        );
    }

    #[test]
    fn only_a_picture_at_an_absolute_path_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let text = dir.path().join("notes.png");
        std::fs::write(&text, "not a picture").unwrap();
        let png = dir.path().join("cat.png");
        std::fs::write(&png, b"\x89PNG\r\n\x1a\nfixture").unwrap();
        let shown = |params: Value| {
            let handled = full(GENERATE_IMAGE, params);
            assert_eq!(now(handled.reply), json!({}), "answered whatever it shows");
            handled.events.len()
        };
        assert_eq!(shown(json!({ "toolCallId": "i", "filePath": text })), 0);
        assert_eq!(
            shown(json!({ "toolCallId": "i", "filePath": "cat.png" })),
            0
        );
        assert_eq!(
            shown(json!({ "toolCallId": "i", "filePath": dir.path() })),
            0
        );
        assert_eq!(
            shown(json!({ "toolCallId": "i", "filePath": dir.path().join("gone.png") })),
            0
        );
        assert_eq!(
            shown(json!({ "toolCallId": "i", "description": "failed" })),
            0
        );
        assert_eq!(
            shown(json!({ "filePath": png })),
            0,
            "no tool call to show it on"
        );
        assert_eq!(shown(json!({ "toolCallId": "i", "filePath": png })), 2);
    }

    #[test]
    fn other_methods_and_other_agents_are_not_handled() {
        let mut state = State::default();
        for method in [
            "cursor/unknown",
            "cursor/list_available_models",
            "session/request_permission",
        ] {
            assert!(
                handle(
                    &mut state,
                    None,
                    method,
                    &json!({}),
                    AccessMode::FullAccess,
                    "Cursor"
                )
                .is_none()
            );
        }
        assert!(State::for_harness(HarnessId::Cursor).is_some());
        for harness in [HarnessId::Grok, HarnessId::Hermes, HarnessId::Devin] {
            assert!(State::for_harness(harness).is_none());
        }
    }
}
