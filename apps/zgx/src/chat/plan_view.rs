//! The agent's plan write-up, for the right panel's Plan tab
//! (ui/screens/panel/plan.luau), and its Build button. The Forge patch
//! `plan-view`, ported from the GPUI app (crates/ui `plan.rs`,
//! `shell/plan_surface.rs`, `composer/plan_build.rs`,
//! `pickers/plan_mode.rs` at `bc422ebff`).
//!
//! Plans have no doc type of their own: the write-up is the freshest prose a
//! tool carried ([`zeron_proto::plan`]: a `.plan.md` document write or an
//! `ExitPlanMode`-style hand-off). The checklist is the composer deck's
//! todos, so a todo list alone is not a plan here.
//!
//! What scripts see, per window:
//!   `forge.plan`   the open chat's plan: { id, whole, markdown?, awaiting,
//!                  todos }, nil with no chat open. `whole`: the transcript
//!                  read is all of it, not only its newest entries (the tab
//!                  comes forward for a write-up only then: one found as an
//!                  old chat's history loads didn't just arrive).
//!                  `awaiting`: the write-up is still waiting to be built.
//!                  `todos`: the transcript holds a todo list as well.
//! Calls:
//!   forge.plan.build({ id, model?, harness?, effort?, fast?, options? })
//!                  leave plan mode and send the build prompt, with the
//!                  chat's unsent pick if the composer holds one. Nothing
//!                  while a turn runs. Refused to a template in preview.
//!
//! A settled entry keeps no JSON (`Entry`), so what each entry says of a
//! plan is read as its frame lands (`heard`) and kept by the entry's id,
//! for as long as the app runs. The order is the view's own entries'.

use std::{
    cell::RefCell,
    collections::HashMap,
    rc::{Rc, Weak},
};

use serde::Deserialize;
use serde_json::{Value as Json, json};
use zeron_proto::ToolCall;
use zeron_proto::plan::{plan_document_write, plan_markdown};
use zgx_script::{ScriptHost, Shared, Value};

use super::{CHATS, Entry, Open, Outcome, View, both, new_id, text};
use crate::engine;

/// What a tool call says of the plan.
#[derive(Clone, Debug, PartialEq)]
enum Fact {
    /// A write-up: a plan document written whole, or a hand-off tool's prose.
    WriteUp(Rc<str>),
    /// The plan document touched without its prose here: an edit or a patch
    /// of it, or a write whose content the doc didn't keep.
    Revised,
    /// A write to the tree: the plan is being built.
    TreeWrite,
    /// A todo list with something in it.
    Todos,
}

/// What the Plan tab shows: the freshest write-up in the transcript.
#[derive(Clone, Debug, PartialEq)]
struct Plan {
    /// The agent's markdown write-up.
    markdown: Rc<str>,
    /// Whether the transcript also holds a todo list, which the Build prompt
    /// tells the agent not to recreate.
    has_todos: bool,
    /// Whether the write-up is still waiting to be built (`read`).
    awaiting: bool,
}

/// A window's `forge.plan`, and the view whose chat it shows.
struct Shown {
    view: Weak<View>,
    plan: Shared,
    /// Whether the view's entries are the chat's whole transcript.
    whole: bool,
}

type Facts = HashMap<Rc<str>, Rc<[Fact]>>;

thread_local! {
    /// What each chat's entries say of a plan, by chat and entry: only the
    /// entries that say anything.
    static FACTS: RefCell<HashMap<String, Facts>> = RefCell::default();
    static SHOWN: RefCell<Vec<Shown>> = RefCell::default();
}

/// `forge.plan` for the window whose open chat is `view`'s, and its Build.
pub(super) fn install(host: &ScriptHost, view: &Rc<View>) {
    show(view, host.shared("forge.plan", Value::Nil));
    let v = view.clone();
    host.async_action("forge.plan.build", move |args| {
        let v = v.clone();
        async move {
            crate::plugins::preview::refuse("forge.plan.build")?;
            v.build_plan(args).await.map(|_| Value::Nil).map_err(String::from)
        }
    });
}

/// `plan` follows `view`'s chat from now on.
fn show(view: &Rc<View>, plan: Shared) {
    SHOWN.with_borrow_mut(|shown| {
        shown.retain(|s| s.view.strong_count() > 0);
        shown.push(Shown { view: Rc::downgrade(view), plan, whole: false });
    });
}

/// `view` moved to another chat (or none): its plan is that chat's, from
/// the rows kept of it if it was open before.
pub(super) fn opened(view: &View) {
    let whole = view.open.borrow().as_ref().is_some_and(|open| open.has_whole);
    publish(view, Some(whole));
}

/// A frame applied to `view`'s chat: what it changed is read for the plan.
pub(super) fn heard(view: &View, frame: &Json) {
    // (Its entries taken by `apply`, a reset leaves its key behind.)
    let reset = frame.get("reset").is_some();
    let since = frame["since"].as_bool() == Some(true);
    let changed = |key: &str| frame[key].as_array().is_some_and(|list| !list.is_empty());
    // (A reply's words, the most frames by far: nothing of a plan.)
    if !(reset || since || changed("upsert") || changed("parts") || changed("remove")) {
        return;
    }
    let whole = {
        let slot = view.open.borrow();
        let Some(open) = slot.as_ref() else { return };
        let tail = frame["historyPending"].as_bool() == Some(true);
        FACTS.with_borrow_mut(|chats| {
            let facts = chats.entry(open.id.clone()).or_default();
            if reset {
                // The whole copy: what it holds, and nothing kept from
                // before. Its newest entries alone (or taken into rows
                // held): those, over what's known of the rest.
                if !tail && !open.has_whole {
                    facts.clear();
                }
                open.entries.iter().for_each(|entry| note(facts, entry));
            } else {
                let ids = frame["upsert"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|up| &up["entry"]["id"])
                    .chain(frame["parts"].as_array().into_iter().flatten().map(|patch| &patch["entry"]))
                    .filter_map(Json::as_str);
                for id in ids {
                    // (From the end: what changes is the newest.)
                    if let Some(entry) = open.entries.iter().rev().find(|e| *e.id == *id) {
                        note(facts, entry);
                    }
                }
            }
            if facts.is_empty() {
                chats.remove(&open.id);
            }
        });
        if reset {
            Some(open.has_whole || !tail)
        } else {
            since.then_some(true)
        }
    };
    publish(view, whole);
}

/// What `entry` says of a plan, kept (or let go, saying nothing now). One
/// settled is as it was noted.
fn note(facts: &mut Facts, entry: &Entry) {
    let Some(json) = &entry.json else { return };
    if entry.id.is_empty() {
        return;
    }
    let found = facts_of(json);
    if found.is_empty() {
        facts.remove(&entry.id);
    } else {
        facts.insert(entry.id.clone(), found.into());
    }
}

/// What an entry's tool calls say of a plan, in the order they were made.
fn facts_of(entry: &Json) -> Vec<Fact> {
    entry["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|part| part["kind"].as_str() == Some("tool"))
        .filter_map(|part| fact_of(&part["call"]))
        .collect()
}

fn fact_of(call: &Json) -> Option<Fact> {
    // Only the calls a plan rides, or a write is, are decoded: the rest
    // (commands, reads, most MCP calls with their inputs) are passed by.
    let named_plan = |name: &Json| name.as_str().is_some_and(|name| name.to_ascii_lowercase().contains("plan"));
    match call["kind"].as_str()? {
        "todo" => return call["items"].as_array().is_some_and(|items| !items.is_empty()).then_some(Fact::Todos),
        "writeFile" | "editFile" | "applyPatch" => {}
        "mcp" if named_plan(&call["tool"]) => {}
        "unknown" if named_plan(&call["name"]) => {}
        _ => return None,
    }
    let call = ToolCall::deserialize(call).ok()?;
    if let Some(markdown) = plan_markdown(&call) {
        return Some(Fact::WriteUp(markdown.into()));
    }
    if plan_document_write(&call).is_some() {
        return Some(Fact::Revised);
    }
    matches!(call, ToolCall::WriteFile { .. } | ToolCall::EditFile { .. } | ToolCall::ApplyPatch { .. }).then_some(Fact::TreeWrite)
}

/// The plan in a transcript's facts, each entry's newest first, or `None`
/// when the agent never wrote one up.
///
/// The write-up is the newest there is. Whether it still waits to be built
/// is `zeron_doc::plan::plan_awaiting_build`'s rule, written again here
/// (zgx doesn't link zeron-doc): the newest of a plan write and a write to
/// the tree answers. A tree write means the plan has been acted on; a plan
/// write (the document written or revised, a hand-off carrying prose) means
/// it has not. Commands don't count (plan mode runs read-only ones
/// throughout), nor do the person's own messages: asking about a plan is
/// not building it.
fn read<'a>(newest_first: impl Iterator<Item = &'a [Fact]>) -> Option<Plan> {
    let (mut markdown, mut awaiting, mut has_todos) = (None, None, false);
    for fact in newest_first.flat_map(|facts| facts.iter().rev()) {
        match fact {
            Fact::WriteUp(text) => {
                awaiting.get_or_insert(true);
                markdown.get_or_insert_with(|| text.clone());
            }
            Fact::Revised => {
                awaiting.get_or_insert(true);
            }
            Fact::TreeWrite => {
                awaiting.get_or_insert(false);
            }
            Fact::Todos => has_todos = true,
        }
    }
    Some(Plan { markdown: markdown?, has_todos, awaiting: awaiting.unwrap_or(false) })
}

/// The plan in `open`'s transcript.
fn plan_of(open: &Open) -> Option<Plan> {
    FACTS.with_borrow(|chats| {
        let facts = chats.get(&open.id)?;
        read(open.entries.iter().rev().filter_map(|entry| facts.get(&entry.id)).map(|facts| &**facts))
    })
}

/// `forge.plan` for `view`, if a window shows its chat's; `whole` when the
/// frame said whether its entries are the whole transcript.
fn publish(view: &View, whole: Option<bool>) {
    let found = SHOWN.with_borrow_mut(|shown| {
        let shown = shown.iter_mut().find(|s| std::ptr::eq(s.view.as_ptr(), view))?;
        if let Some(whole) = whole {
            shown.whole = whole;
        }
        Some((shown.plan.clone(), shown.whole))
    });
    let Some((shared, whole)) = found else { return };
    let value = match view.open.borrow().as_ref() {
        None => Value::Nil,
        Some(open) => {
            let plan = plan_of(open);
            let mut fields = vec![
                ("id", Value::from(open.id.as_str())),
                ("whole", Value::Bool(whole && open.heard)),
                ("awaiting", Value::Bool(plan.as_ref().is_some_and(|plan| plan.awaiting))),
                ("todos", Value::Bool(plan.as_ref().is_some_and(|plan| plan.has_todos))),
            ];
            fields.extend(plan.map(|plan| ("markdown", Value::Str(plan.markdown))));
            Value::record(fields)
        }
    };
    // (Set with nothing of this module's held: what follows it may ask more.)
    shared.set(value);
}

/// The two paragraphs the Build prompt is built from ([`build_prompt`]).
const BUILD_INTRO: &str = "Implement the plan as specified, it is above in this conversation for your reference.";
const BUILD_TODOS: &str = "To-do's from the plan have already been created. Do not create them again. Mark them as in_progress as you work, starting with the first one. Don't stop until you have completed all the to-dos.";

/// The prompt the Build button sends: the plan's title (when it has a
/// heading), the instruction to implement it, and, only when the agent
/// already made a todo list, a note not to recreate the todos. The write-up
/// is already in the conversation, so it is referenced rather than repeated.
fn build_prompt(plan: &Plan) -> String {
    let mut paras: Vec<String> = Vec::new();
    if let Some(title) = plan_title(&plan.markdown) {
        paras.push(title);
    }
    paras.push(BUILD_INTRO.to_string());
    if plan.has_todos {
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

/// Whether a Mode choice is a plan mode (`plan`, `planning`, …). Mode ids are
/// the harness's own, so this matches by name rather than a fixed list.
fn is_plan_mode(mode: &str) -> bool {
    mode.to_ascii_lowercase().contains("plan")
}

/// A chat's config out of plan mode: its Plan toggle off, and a plan mode
/// picked as its Mode option dropped, so the option goes back to its
/// default. Any other mode stays as it is. `None` when it's in neither.
fn left_plan_mode(config: &Json) -> Option<Json> {
    let mut next = config.clone();
    let fields = next.as_object_mut()?;
    let mut left = false;
    if fields.get("plan").and_then(Json::as_bool) == Some(true) {
        fields.remove("plan");
        left = true;
    }
    if let Some(options) = fields.get_mut("modelOptions").and_then(Json::as_object_mut)
        && options.get("mode").and_then(Json::as_str).is_some_and(is_plan_mode)
    {
        options.remove("mode");
        left = true;
    }
    left.then_some(next)
}

/// The send Build makes (`View::send`'s request): the prompt to `chat`, with
/// what the composer has picked for its next message and not yet sent
/// (`pick`: model, harness, effort, fast, options), less a plan mode.
fn build_request(chat: &str, prompt: &str, pick: &Value) -> Value {
    let mut fields: Vec<(Rc<str>, Value)> = vec![
        ("session".into(), Value::from(chat)),
        ("text".into(), Value::from(prompt)),
        ("message_id".into(), Value::from(new_id().as_str())),
    ];
    for key in ["model", "harness", "effort", "fast"] {
        if let Some(value) = pick.field(key).filter(|value| !matches!(value, Value::Nil)) {
            fields.push((key.into(), value.clone()));
        }
    }
    if let Some(Value::Map(options)) = pick.field("options") {
        let kept: Vec<(Rc<str>, Value)> = options
            .iter()
            .filter(|(key, choice)| !(&**key == "mode" && matches!(choice, Value::Str(mode) if is_plan_mode(mode))))
            .cloned()
            .collect();
        fields.push(("options".into(), Value::record(kept)));
    }
    Value::record(fields)
}

impl View {
    /// Leave plan mode and send the plan back to be built. The chat's config
    /// is changed here at once, so the send reads the mode it just set; the
    /// engine hears the config first and the message right behind it. A
    /// no-op while a turn is running: Build answers a finished plan, and the
    /// tab hides the button then anyway.
    async fn build_plan(self: &Rc<Self>, args: Value) -> Result<(), Outcome> {
        let chats = CHATS.with(Rc::clone);
        let id = args.field("id").map(text).filter(|id| !id.is_empty()).ok_or("missing")?;
        let plan = self.open.borrow().as_ref().filter(|open| open.id == id).and_then(plan_of).ok_or("missing")?;
        if chats.running(&id) {
            return Ok(());
        }
        let chat = chats.chat(&id).ok_or("missing")?;
        let request = build_request(&id, &build_prompt(&plan), &args);
        let Some(config) = left_plan_mode(&chat["config"]) else {
            return self.send(request).await;
        };
        // Shown at once; the engine's word follows.
        if let Some(chat) = chats.chats.borrow_mut().get_mut(&id) {
            chat["config"] = config.clone();
        }
        chats.publish_views();
        let engine = engine::get();
        let configure = engine.call("Mutate", json!({ "op": "setChatConfig", "chatId": id, "config": config }));
        let (configured, sent) = both(configure, self.send(request)).await;
        if let Err(error) = configured {
            eprintln!("zeron-zgx: plan: {id}: leaving plan mode didn't reach the chat's config: {error}");
        }
        sent
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::Cell,
        future::Future,
        task::{Context, Waker},
    };

    use zgx_script::testing::TestApp;

    use super::super::{WHOLE_TAIL, draft_value};
    use super::*;

    fn tool(call: Json) -> Json {
        json!({ "id": "t", "kind": "tool", "call": call, "resolved": true })
    }

    fn todo(items: &[(&str, bool)]) -> Json {
        let items: Vec<Json> = items
            .iter()
            .map(|(text, done)| json!({ "text": text, "status": if *done { "completed" } else { "pending" } }))
            .collect();
        tool(json!({ "kind": "todo", "items": items }))
    }

    fn write_up(markdown: &str) -> Json {
        tool(json!({ "kind": "writeFile", "path": "/Users/x/.cursor/plans/fix-it.plan.md", "content": markdown }))
    }

    fn hand_off(markdown: &str) -> Json {
        tool(json!({ "kind": "unknown", "name": "ExitPlanMode", "input": { "plan": markdown } }))
    }

    fn edit(path: &str) -> Json {
        tool(json!({ "kind": "editFile", "path": path }))
    }

    fn exec(command: &str) -> Json {
        tool(json!({ "kind": "exec", "command": command }))
    }

    fn words(text: &str) -> Json {
        json!({ "id": "p", "kind": "text", "text": text })
    }

    fn assistant(id: &str, parts: Vec<Json>) -> Json {
        json!({ "id": id, "role": "assistant", "status": "complete", "parts": parts, "createdAt": 1_762_000_000_000_i64 })
    }

    fn user(id: &str, text: &str) -> Json {
        json!({ "id": id, "role": "user", "parts": [words(text)], "createdAt": 1_762_000_000_000_i64 })
    }

    /// The plan in a transcript, oldest entry first.
    fn latest_plan(transcript: &[Json]) -> Option<Plan> {
        let facts: Vec<Vec<Fact>> = transcript.iter().map(facts_of).collect();
        read(facts.iter().rev().map(Vec::as_slice))
    }

    fn awaiting(transcript: &[Json]) -> bool {
        // (Whether or not there's a write-up to show: the rule alone.)
        let facts: Vec<Vec<Fact>> = transcript.iter().map(facts_of).collect();
        facts
            .iter()
            .rev()
            .flat_map(|facts| facts.iter().rev())
            .find_map(|fact| match fact {
                Fact::WriteUp(_) | Fact::Revised => Some(true),
                Fact::TreeWrite => Some(false),
                Fact::Todos => None,
            })
            .unwrap_or(false)
    }

    // -- crates/ui/src/plan.rs's tests -----------------------------------------

    #[test]
    fn a_transcript_without_a_write_up_has_no_plan() {
        assert_eq!(latest_plan(&[]), None);
        assert_eq!(latest_plan(&[assistant("a", vec![words("no plan here")])]), None);
        // An ordinary file write carries no write-up.
        let source = assistant("a", vec![tool(json!({ "kind": "writeFile", "path": "src/main.rs", "content": "fn main() {}" }))]);
        assert_eq!(latest_plan(&[source]), None);
        // A checklist alone is the deck's todos, not a plan.
        assert_eq!(latest_plan(&[assistant("a", vec![todo(&[("a", false)])])]), None);
    }

    #[test]
    fn the_newest_write_up_wins_and_notes_the_todos() {
        let transcript = [
            assistant("a", vec![write_up("first approach")]),
            assistant("b", vec![hand_off("second approach"), todo(&[("b", false), ("c", false)])]),
        ];
        let plan = latest_plan(&transcript).expect("a plan");
        assert_eq!(&*plan.markdown, "second approach");
        assert!(plan.has_todos);

        let emptied = [assistant("a", vec![write_up("just prose"), todo(&[])])];
        assert!(!latest_plan(&emptied).expect("a plan").has_todos);
    }

    #[test]
    fn build_prompt_leads_with_the_title_and_notes_the_todos() {
        let transcript = [assistant("a", vec![write_up("# Refactor the loader\n\nDetails follow."), todo(&[("read", true), ("fix", false)])])];
        let plan = latest_plan(&transcript).expect("a plan");
        assert_eq!(build_prompt(&plan), format!("Refactor the loader\n\n{BUILD_INTRO}\n\n{BUILD_TODOS}"));

        let bare = [assistant("a", vec![write_up("Just prose, no heading.")])];
        let plan = latest_plan(&bare).expect("a plan");
        assert_eq!(build_prompt(&plan), BUILD_INTRO);
    }

    // (Its fourth, `only_a_write_up_the_previous_frame_lacked_brings_the_pane_
    // forward`, is the script's rule now: ui/tests/plan_view.test.luau.)

    // -- crates/doc/src/plan.rs's tests, for the rule written again here -------

    #[test]
    fn written_plan_waits_for_build() {
        assert!(awaiting(&[assistant("a", vec![write_up("# Build it\n\nDetails.")])]));
        assert!(awaiting(&[assistant("a", vec![hand_off("# Do it")])]));
        assert!(latest_plan(&[assistant("a", vec![hand_off("# Do it")])]).expect("a plan").awaiting);
    }

    #[test]
    fn tree_write_retires_the_pending_plan() {
        let built = [assistant("a", vec![write_up("# Build it")]), user("u", "go ahead"), assistant("b", vec![edit("src/main.rs")])];
        assert!(!awaiting(&built));
        assert!(!latest_plan(&built).expect("still a plan to read").awaiting);
        // The same turn: a plan followed by an edit is already under way…
        assert!(!awaiting(&[assistant("a", vec![write_up("# Build it"), edit("src/main.rs")])]));
        // …and an edit followed by a plan is a plan for the rest.
        assert!(awaiting(&[assistant("a", vec![edit("src/main.rs"), write_up("# Build it")])]));
        // A patch that names a file is a write; one that names none, too.
        assert!(!awaiting(&[assistant("a", vec![write_up("# Build it"), tool(json!({ "kind": "applyPatch", "path": "src/lib.rs" }))])]));
        assert!(!awaiting(&[assistant("a", vec![write_up("# Build it"), tool(json!({ "kind": "applyPatch" }))])]));
    }

    /// Asking about the plan is not building it, and neither is running
    /// read-only commands.
    #[test]
    fn talking_and_commands_do_not_retire_it() {
        assert!(awaiting(&[
            assistant("a", vec![write_up("# Build it")]),
            user("u", "did you make the PR?"),
            assistant("b", vec![exec("git status")]),
        ]));
    }

    /// Plan modes revise the write-up with ordinary file tools, so the turn
    /// that hands the plan over often ends on an edit of the plan itself.
    #[test]
    fn revising_the_plan_document_leaves_it_awaiting_build() {
        let revised = [assistant("a", vec![write_up("# Build it"), edit("/Users/x/.cursor/plans/fix-it.plan.md")])];
        assert!(awaiting(&revised));
        assert_eq!(&*latest_plan(&revised).expect("a plan").markdown, "# Build it");
        // (A plan document written with its content dropped by the doc.)
        assert!(awaiting(&[assistant("a", vec![edit("src/a.rs"), tool(json!({ "kind": "writeFile", "path": "a.plan.md" }))])]));
    }

    #[test]
    fn a_checklist_without_prose_is_not_awaiting_build() {
        assert!(!awaiting(&[user("u", "go"), assistant("a", vec![todo(&[("build it", false)])])]));
        assert!(!awaiting(&[]));
    }

    /// Only a plan's calls and writes are decoded: a tool merely named like
    /// one, or one that carries `plan` under another name, says nothing.
    #[test]
    fn other_tools_say_nothing_of_a_plan() {
        let bash = tool(json!({ "kind": "unknown", "name": "Bash", "input": { "plan": "not a plan tool" } }));
        let blank = tool(json!({ "kind": "unknown", "name": "ExitPlanMode", "input": { "plan": "   " } }));
        let mcp = tool(json!({ "kind": "mcp", "server": "s", "tool": "create_plan", "input": { "plan": "# From MCP" } }));
        assert_eq!(facts_of(&assistant("a", vec![bash, blank, exec("ls")])), vec![]);
        assert_eq!(facts_of(&assistant("a", vec![mcp])), vec![Fact::WriteUp("# From MCP".into())]);
    }

    // -- crates/ui/src/pickers/plan_mode.rs's ---------------------------------

    #[test]
    fn plan_modes_are_recognised_by_name() {
        assert!(is_plan_mode("plan"));
        assert!(is_plan_mode("Plan"));
        assert!(is_plan_mode("planning"));
        assert!(!is_plan_mode("default"));
        assert!(!is_plan_mode("bypassPermissions"));
        assert!(!is_plan_mode("agent"));
    }

    #[test]
    fn leaving_plan_mode_turns_the_toggle_off_and_drops_a_plan_mode_pick() {
        // Upstream's Plan toggle.
        let toggled = json!({ "harness": "claude-code", "model": "opus", "plan": true, "modelOptions": { "fastMode": "on" } });
        assert_eq!(left_plan_mode(&toggled), Some(json!({ "harness": "claude-code", "model": "opus", "modelOptions": { "fastMode": "on" } })));
        // A plan mode picked as the Mode option: back to its default, the rest kept.
        let picked = json!({ "harness": "cursor", "modelOptions": { "mode": "plan", "speed": "fast" } });
        assert_eq!(left_plan_mode(&picked), Some(json!({ "harness": "cursor", "modelOptions": { "speed": "fast" } })));
        // Both at once.
        let both = json!({ "plan": true, "modelOptions": { "mode": "Planning" } });
        assert_eq!(left_plan_mode(&both), Some(json!({ "modelOptions": {} })));
        // Any other mode the person picked stays as it is; nothing to leave.
        assert_eq!(left_plan_mode(&json!({ "harness": "cursor", "modelOptions": { "mode": "agent" } })), None);
        assert_eq!(left_plan_mode(&json!({ "harness": "codex", "plan": false })), None);
        assert_eq!(left_plan_mode(&Json::Null), None);
    }

    #[test]
    fn the_build_send_carries_the_unsent_pick_less_a_plan_mode() {
        let pick = Value::record([
            ("id", Value::from("c")),
            ("model", Value::from("codex/gpt")),
            ("harness", Value::from("codex")),
            ("fast", Value::Bool(false)),
            ("options", Value::record([("mode", Value::from("plan")), ("speed", Value::from("fast"))])),
        ]);
        let request: Json = serde_json::from_str(&build_request("c", "Build it", &pick).to_json()).unwrap();
        assert_eq!(request["session"], "c");
        assert_eq!(request["text"], "Build it");
        assert!(request["message_id"].as_str().is_some_and(|id| !id.is_empty()));
        assert_eq!(request["model"], "codex/gpt");
        assert_eq!(request["harness"], "codex");
        assert_eq!(request["fast"], false);
        assert_eq!(request["options"], json!({ "speed": "fast" }));
        assert!(request.get("effort").is_none() && request.get("id").is_none());
        // No pick: the chat's own config runs it.
        let bare: Json = serde_json::from_str(&build_request("c", "Build it", &Value::record([("id", Value::from("c"))])).to_json()).unwrap();
        assert!(bare.get("model").is_none() && bare.get("options").is_none());
    }

    // -- the host: frames in, `forge.plan` out, Build ---------------------------

    fn window(chat: &str) -> (TestApp, Rc<View>, Shared) {
        let app = TestApp::new(|runtime| ScriptHost::inline(runtime, "app", "return ui.text { \"x\" }"));
        let view = Rc::new(View {
            session: app.host.shared("t.session", Value::Nil),
            messages: app.host.shared("t.messages", Value::List(Rc::from([]))),
            subagents: app.host.shared("t.subagents", Value::List(Rc::from([]))),
            draft: app.host.shared("t.draft", draft_value("", "")),
            rpc: RefCell::default(),
            open: RefCell::new(Some(Open { id: chat.into(), ..Open::default() })),
            pending: RefCell::default(),
            generation: Cell::new(0),
            snapshot: Cell::new(false),
        });
        let plan = app.host.shared("forge.plan", Value::Nil);
        show(&view, plan.clone());
        (app, view, plan)
    }

    fn said(plan: &Shared) -> Json {
        plan.with_untracked(|value| serde_json::from_str(&value.to_json()).unwrap())
    }

    fn messages(view: &View) -> String {
        view.messages.with_untracked(|value| value.to_json())
    }

    #[test]
    fn the_plan_follows_the_transcript_as_its_frames_land() {
        let (_app, view, plan) = window("c");
        assert_eq!(said(&plan), Json::Null, "nothing said before a frame");
        // Its newest entries first: no plan in them, and not yet the whole of it.
        view.heard_frame(json!({ "reset": [user("u2", "and then?"), assistant("a2", vec![words("Thinking.")])], "historyPending": true, "count": 2 }));
        assert_eq!(said(&plan), json!({ "id": "c", "whole": false, "awaiting": false, "todos": false }));
        // The whole copy: the plan was in its history all along.
        view.heard_frame(json!({ "reset": [
            user("u1", "plan it"),
            assistant("a1", vec![write_up("# First\n\nSteps."), todo(&[("one", false)])]),
            user("u2", "and then?"),
            assistant("a2", vec![words("Thinking.")]),
        ], "count": 4 }));
        assert_eq!(said(&plan), json!({ "id": "c", "whole": true, "markdown": "# First\n\nSteps.", "awaiting": true, "todos": true }));
        // A reply's words change nothing of it.
        view.heard_frame(json!({ "upsert": [{ "after": "a2", "entry": user("u3", "revise it") }], "count": 5 }));
        assert_eq!(said(&plan)["markdown"], "# First\n\nSteps.");
        // A newer write-up arrives as a part of the reply being written.
        let writing = json!({ "id": "a3", "role": "assistant", "status": "streaming", "parts": [words("On it.")], "createdAt": 1_762_000_000_000_i64 });
        view.heard_frame(json!({ "upsert": [{ "after": "u3", "entry": writing }], "count": 6 }));
        let mut second = hand_off("# Second");
        second["id"] = json!("t2");
        view.heard_frame(json!({ "parts": [{ "entry": "a3", "at": 1, "part": second, "len": 2 }], "count": 6 }));
        assert_eq!(said(&plan)["markdown"], "# Second");
        assert_eq!(said(&plan)["awaiting"], true);
        // The agent starts on it: a write to the tree, and it waits no more.
        let mut write = edit("src/main.rs");
        write["id"] = json!("t3");
        view.heard_frame(json!({ "parts": [{ "entry": "a3", "at": 2, "part": write, "len": 3 }], "count": 6 }));
        assert_eq!(said(&plan), json!({ "id": "c", "whole": true, "markdown": "# Second", "awaiting": false, "todos": true }));
        // The entry that held it removed: the one before it shows again.
        view.heard_frame(json!({ "remove": ["a3"], "count": 5 }));
        assert_eq!(said(&plan), json!({ "id": "c", "whole": true, "markdown": "# First\n\nSteps.", "awaiting": true, "todos": true }));
        assert_eq!(view.generation.get(), 0, "no frame asked for the whole copy again");
    }

    /// zgx drops a settled entry's JSON once its row is built. The plan in
    /// one still shows, and still waits, however far back it is.
    #[test]
    fn a_plan_in_a_settled_entry_still_shows() {
        let (_app, view, plan) = window("c");
        let mut transcript = vec![user("u0", "plan it"), assistant("a0", vec![write_up("# Old plan")])];
        for n in 1..=40 {
            transcript.push(user(&format!("u{n}"), "what about this?"));
            transcript.push(assistant(&format!("a{n}"), vec![words("Still planning."), exec("git status")]));
        }
        view.heard_frame(json!({ "reset": transcript, "count": 82 }));
        assert_eq!(said(&plan)["markdown"], "# Old plan");
        // Its rows built: all but the newest are left without their JSON
        // (`step`, `settle`).
        {
            let mut open = view.open.borrow_mut();
            let entries = &mut open.as_mut().unwrap().entries;
            let settled = entries.len() - WHOLE_TAIL;
            entries.iter_mut().take(settled).for_each(|entry| entry.json = None);
            assert!(entries[1].json.is_none(), "the entry with the plan is settled: its JSON is gone");
        }
        // A later frame reads it again from what was noted.
        view.heard_frame(json!({ "upsert": [{ "after": "a40", "entry": user("u41", "ok") }], "count": 83 }));
        assert_eq!(said(&plan), json!({ "id": "c", "whole": true, "markdown": "# Old plan", "awaiting": true, "todos": false }));
    }

    /// A chat opened again with the rows kept of it: they are the whole
    /// transcript, so a write-up the engine says came since is one that
    /// arrived, and the engine's opening tail doesn't make them less.
    #[test]
    fn rows_kept_are_the_whole_transcript() {
        let (_app, view, plan) = window("c");
        view.heard_frame(json!({ "reset": [user("u1", "hello"), assistant("a1", vec![words("Hi.")])], "count": 2 }));
        // Let go and opened again, as `open_chat` does with a chat kept.
        view.open.borrow_mut().as_mut().unwrap().has_whole = true;
        opened(&view);
        assert_eq!(said(&plan), json!({ "id": "c", "whole": true, "awaiting": false, "todos": false }));
        view.heard_frame(json!({ "reset": [assistant("a1", vec![words("Hi.")])], "historyPending": true, "count": 1 }));
        assert_eq!(said(&plan)["whole"], true, "the tail is taken into the rows held");
        view.heard_frame(json!({ "since": true, "upsert": [{ "after": "a1", "entry": assistant("a2", vec![write_up("# While away")]) }], "count": 3 }));
        assert_eq!(said(&plan), json!({ "id": "c", "whole": true, "markdown": "# While away", "awaiting": true, "todos": false }));
        // Another chat opened in the window: its own, nothing known of it yet.
        *view.open.borrow_mut() = Some(Open { id: "d".into(), ..Open::default() });
        opened(&view);
        assert_eq!(said(&plan), json!({ "id": "d", "whole": false, "awaiting": false, "todos": false }));
        // No chat: none.
        *view.open.borrow_mut() = None;
        opened(&view);
        assert_eq!(said(&plan), Json::Null);
    }

    /// Build: the chat leaves plan mode at once (upstream's Plan toggle off,
    /// a plan Mode pick dropped) and the build prompt is on its way, read
    /// from the config it just set. There's no engine here, so the send
    /// stops at its first hand-off, the prompt showing as sending.
    #[test]
    fn build_leaves_plan_mode_and_sends_the_build_prompt() {
        let (_app, view, plan) = window("plan-chat");
        CHATS.with(|chats| {
            chats.made(
                "plan-chat",
                json!({ "id": "plan-chat", "config": { "harness": "cursor", "model": "auto", "plan": true, "modelOptions": { "mode": "plan" } } }),
            );
        });
        view.heard_frame(json!({ "reset": [
            user("u1", "plan it"),
            assistant("a1", vec![write_up("# Refactor the loader\n\nDetails follow."), todo(&[("read", false)])]),
        ], "count": 2 }));
        assert_eq!(said(&plan)["awaiting"], true);
        let builder = view.clone();
        let mut building = Box::pin(async move { builder.build_plan(Value::record([("id", Value::from("plan-chat"))])).await });
        assert!(building.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending());
        let config = CHATS.with(|chats| chats.chat("plan-chat").unwrap()["config"].clone());
        assert_eq!(config, json!({ "harness": "cursor", "model": "auto", "modelOptions": {} }), "out of plan mode, the rest as it was");
        let shown = messages(&view);
        assert!(shown.contains("Refactor the loader") && shown.contains(BUILD_INTRO) && shown.contains("Do not create them again"), "{shown}");
        assert!(shown.contains("\"waiting\":\"sending\""), "{shown}");
    }

    /// Build answers a finished plan: with no write-up, or for another chat
    /// than the one open, it's refused; while a turn runs it does nothing.
    #[test]
    fn build_needs_a_plan_and_no_turn_running() {
        let (_app, view, _plan) = window("idle-chat");
        CHATS.with(|chats| chats.made("idle-chat", json!({ "id": "idle-chat", "config": { "harness": "codex", "plan": true } })));
        let build = |view: &Rc<View>, chat: &str| {
            let (builder, chat) = (view.clone(), chat.to_owned());
            let mut building = Box::pin(async move { builder.build_plan(Value::record([("id", Value::from(chat.as_str()))])).await });
            building.as_mut().poll(&mut Context::from_waker(Waker::noop()))
        };
        view.heard_frame(json!({ "reset": [user("u1", "hello"), assistant("a1", vec![todo(&[("a", false)])])], "count": 2 }));
        assert_eq!(build(&view, "idle-chat"), std::task::Poll::Ready(Err("missing")), "no write-up to build");
        view.heard_frame(json!({ "upsert": [{ "after": "a1", "entry": assistant("a2", vec![write_up("# Plan")]) }], "count": 3 }));
        assert_eq!(build(&view, "other-chat"), std::task::Poll::Ready(Err("missing")), "not the chat open");
        // A turn running: nothing sent, and the chat stays in plan mode.
        let now = super::super::now_seconds() * 1000;
        CHATS.with(|chats| {
            chats.sessions.borrow_mut().insert("idle-chat".into(), json!({ "chatId": "idle-chat", "status": "working", "startedAt": now, "updatedAt": now }));
            assert!(chats.running("idle-chat"), "the session reads as running");
        });
        assert_eq!(build(&view, "idle-chat"), std::task::Poll::Ready(Ok(())));
        assert_eq!(CHATS.with(|chats| chats.chat("idle-chat").unwrap()["config"]["plan"].clone()), json!(true));
        assert!(!messages(&view).contains(BUILD_INTRO), "nothing was sent");
    }
}
