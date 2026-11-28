//! Forge: managing a Zeron Agent (docs/agents.md), for the New Agent sheet
//! (ui/screens/shell/forge_agent_sheet.luau) and the Agent pane
//! (ui/screens/panel/forge_agent_pane.luau). The rules only: what a row
//! says of its settings, the Board a ledger makes, what a form sends.
//! src/forge_agents.rs holds the state and makes the calls.
//!
//! The Board (an entry of `forge.agents.detail`):
//!
//!   board = { { column, tasks = { { id, title, status, attempts, check?,
//!     worker?, chat?, live, open } } } }
//!
//! `column` is "running", "checking" (verifying or in review), "pending",
//! "blocked", "done" or "cancelled": only the ones with a task, in that
//! order, each column's tasks in the ledger's. `check` is the newest
//! acceptance check across the task's attempts ("passed" or "failed");
//! `chat` the worker a card links to (the live attempt's, else the last
//! one's) and `live` whether it still runs; `open` says the task can still
//! be cancelled.

use serde_json::{Value as Json, json};
use zeron_proto::{
    ChatConfig, HarnessId, ReasoningLevel, SandboxLevel,
    agent_ledger::{Task, TaskStatus},
    agents::{AgentLimits, AgentPatch, AgentRow, AgentState, Autonomy, MAX_AGENT_NAME_CHARS, MAX_AGENT_WIDTH, MAX_ATTEMPTS_PER_TASK, look},
};

use super::{host_target, name_refused, with_target};

/// What a row says of its settings, beside what the sidebar reads:
/// `autonomy`, the limits (`width` workers at once, `attempts` per task),
/// its `home` folder on the host, the `icon` and `tint_key` as the registry
/// has them (what the picker marks as chosen) and its `projects`.
pub(super) fn settings_into(row: &AgentRow, out: &mut Json) {
    out["autonomy"] = json!(row.autonomy);
    out["width"] = json!(row.limits.width);
    out["attempts"] = json!(row.limits.attempts_per_task);
    out["home"] = json!(row.home);
    out["icon"] = json!(row.icon);
    out["tint_key"] = json!(row.tint);
    out["projects"] = json!(row.space_ids);
}

/// What the pickers offer and the steppers stop at (`forge.agents.look`):
/// the icons in the picker's order, the tints (each its key and colour), and
/// the limits' upper bounds.
pub(super) fn look_value() -> Json {
    let tints: Vec<Json> = look::TINTS
        .iter()
        .map(|tint| json!({ "key": tint.key, "label": tint.label, "color": format!("#{:06x}", tint.rgb) }))
        .collect();
    json!({
        "icons": look::ICONS,
        "tints": tints,
        "max_width": MAX_AGENT_WIDTH,
        "max_attempts": MAX_ATTEMPTS_PER_TASK,
        "max_name": MAX_AGENT_NAME_CHARS,
    })
}

/// The Board's columns, in the order they show.
const COLUMNS: [&str; 6] = ["running", "checking", "pending", "blocked", "done", "cancelled"];

fn column_of(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Running => "running",
        TaskStatus::Verifying | TaskStatus::Review => "checking",
        TaskStatus::Pending => "pending",
        TaskStatus::Blocked => "blocked",
        TaskStatus::Done => "done",
        TaskStatus::Cancelled => "cancelled",
    }
}

/// The newest acceptance check run for `task`, across its attempts: whether
/// it passed.
fn latest_check(task: &Task) -> Option<bool> {
    task.attempts.iter().rev().find_map(|attempt| attempt.check.as_ref()).map(|check| check.passed)
}

/// The chat a task's card links to: the live worker, else the last one.
fn worker_chat(task: &Task) -> Option<(&str, bool)> {
    if let Some(live) = task.live_attempt() {
        return Some((live.chat_id.as_str(), true));
    }
    task.attempts.last().map(|attempt| (attempt.chat_id.as_str(), false))
}

/// The tasks in an `AgentDetail`'s ledger; ones this build can't read are
/// left out.
pub(super) fn tasks_of(detail: &Json) -> Vec<Task> {
    detail["ledger"]["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|task| serde_json::from_value(task.clone()).ok())
        .collect()
}

/// The memory files in an `AgentDetail` (paths under the home folder).
pub(super) fn memory_of(detail: &Json) -> Vec<String> {
    detail["memoryFiles"].as_array().into_iter().flatten().filter_map(|path| path.as_str().map(str::to_owned)).collect()
}

/// The Board: the columns that have a task, in `COLUMNS`' order, tasks in
/// the ledger's (creation) order within each.
pub(super) fn board_value(tasks: &[Task]) -> Json {
    let columns: Vec<Json> = COLUMNS
        .into_iter()
        .filter_map(|column| {
            let cards: Vec<Json> = tasks
                .iter()
                .filter(|task| column_of(task.status) == column)
                .map(|task| {
                    let worker = worker_chat(task);
                    json!({
                        "id": task.id,
                        "title": task.title,
                        "status": task.status,
                        "attempts": task.attempts.len(),
                        "check": latest_check(task).map(|passed| if passed { "passed" } else { "failed" }),
                        "chat": worker.map(|(chat, _)| chat),
                        "live": worker.is_some_and(|(_, live)| live),
                        "open": !task.status.is_closed(),
                    })
                })
                .collect();
            (!cards.is_empty()).then(|| json!({ "column": column, "tasks": cards }))
        })
        .collect();
    Json::Array(columns)
}

/// What an Agent's host says of it beside its prompts (an entry of
/// `forge.agents.detail`): the Board and the memory files. `read` false
/// until the host answered; `reachable` false when it could not be asked.
pub(super) fn detail_value(tasks: Option<&[Task]>, memory: &[String], unreachable: bool) -> Json {
    json!({
        "read": tasks.is_some(),
        "reachable": !unreachable,
        "board": board_value(tasks.unwrap_or_default()),
        "memory": memory,
    })
}

fn field<'a>(args: &'a Json, key: &str) -> Option<&'a str> {
    args[key].as_str().map(str::trim).filter(|text| !text.is_empty())
}

fn autonomy_of(args: &Json) -> Result<Option<Autonomy>, String> {
    match field(args, "autonomy") {
        Some(named) => serde_json::from_value(json!(named)).map(Some).map_err(|_| "autonomy".to_owned()),
        None => Ok(None),
    }
}

/// `CreateAgent`'s params for the New Agent sheet's form:
///
///   { name, icon?, tint?, projects, device?, harness, model?, reasoning?,
///     autonomy?, directive? }
///
/// The name trimmed, a blank directive left out, the coordinator a chat on
/// `harness` that may write in its workspace. `device` is the host the form
/// worked out (its projects' device): the call names it only when it's
/// another device than `here`. Refused as "empty", "long" or "invalid" (the
/// name), "harness" (none picked) or "autonomy".
pub(super) fn create_params(form: &Json, here: Option<&str>) -> Result<Json, String> {
    let name = form["name"].as_str().unwrap_or_default().trim();
    name_refused(name).map_or(Ok(()), |why| Err(why.to_owned()))?;
    let harness: HarnessId =
        field(form, "harness").and_then(|id| serde_json::from_value(json!(id)).ok()).ok_or_else(|| "harness".to_owned())?;
    let reasoning: Option<ReasoningLevel> = field(form, "reasoning").and_then(|level| serde_json::from_value(json!(level)).ok());
    let coordinator = ChatConfig {
        harness,
        model: field(form, "model").map(str::to_owned),
        reasoning,
        model_options: Default::default(),
        sandbox: SandboxLevel::WorkspaceWrite,
        access: Default::default(),
        plan: false,
    };
    let projects: Vec<&str> = form["projects"].as_array().into_iter().flatten().filter_map(Json::as_str).collect();
    let mut params = json!({
        "name": name,
        "spaceIds": projects,
        "coordinator": coordinator,
        "autonomy": autonomy_of(form)?.unwrap_or_default(),
    });
    for key in ["directive", "icon", "tint"] {
        if let Some(value) = field(form, key) {
            params[key] = value.into();
        }
    }
    let target = field(form, "device").and_then(|host| host_target(host, here));
    Ok(with_target(params, target.as_deref()))
}

/// A limit a stepper asked for, kept within `1..=max`.
fn limit(asked: &Json, max: u32) -> Option<u32> {
    asked.as_f64().map(|n| (n.round() as i64).clamp(1, i64::from(max)) as u32)
}

/// `UpdateAgent`'s patch for what the Agent pane's Settings changed:
///
///   { icon?, tint?, clear_icon?, clear_tint?, autonomy?, width?,
///     attempts?, state? }
///
/// Only what's named is sent. A limit is kept in bounds and sent with the
/// other one as `row` has it (the registry writes both); `state` is
/// "active", "paused" or "archived". Refused with the field's name.
pub(super) fn patch_of(change: &Json, row: &AgentRow) -> Result<AgentPatch, String> {
    let mut patch = AgentPatch::default();
    if change["clear_icon"].as_bool() == Some(true) {
        patch.icon = Some(None);
    } else if let Some(icon) = field(change, "icon") {
        patch.icon = Some(Some(icon.to_owned()));
    }
    if change["clear_tint"].as_bool() == Some(true) {
        patch.tint = Some(None);
    } else if let Some(tint) = field(change, "tint") {
        patch.tint = Some(Some(tint.to_owned()));
    }
    patch.autonomy = autonomy_of(change)?;
    let (width, attempts) = (limit(&change["width"], MAX_AGENT_WIDTH), limit(&change["attempts"], MAX_ATTEMPTS_PER_TASK));
    if width.is_some() || attempts.is_some() {
        patch.limits = Some(AgentLimits {
            width: width.unwrap_or(row.limits.width),
            attempts_per_task: attempts.unwrap_or(row.limits.attempts_per_task),
        });
    }
    if let Some(state) = field(change, "state") {
        let state: AgentState = serde_json::from_value(json!(state)).map_err(|_| "state".to_owned())?;
        patch.state = Some(state);
    }
    patch.validate()?;
    Ok(patch)
}

/// The harnesses a new Agent's coordinator may run on, from `ListHarnesses`
/// as its would-be host answered: the installed ones that are on (the test
/// harness only when `mock`), each `{ id, label }`.
pub(super) fn harnesses_value(list: &Json, mock: bool) -> Json {
    let offered: Vec<Json> = list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| {
            let id = h["id"].as_str()?;
            let on = if id == "mock" { mock } else { h["installed"].as_bool() != Some(false) && h["enabled"].as_bool() != Some(false) };
            on.then(|| json!({ "id": id, "label": h["name"].as_str().unwrap_or(id) }))
        })
        .collect();
    Json::Array(offered)
}

/// A harness's models, from `ListModels`: each `{ id, label, default,
/// reasoning? }`. One is the default: the one the harness marks, else the
/// first. `reasoning` is where a coordinator on it starts: High when the
/// model offers it, else Medium, else its first level; none for a model
/// with no levels.
pub(super) fn models_value(list: &Json) -> Json {
    let listed: Vec<&Json> = list.as_array().into_iter().flatten().filter(|m| m["id"].is_string()).collect();
    let marked = listed.iter().position(|m| m["default"].as_bool() == Some(true)).unwrap_or(0);
    let models: Vec<Json> = listed
        .iter()
        .enumerate()
        .map(|(at, m)| {
            let levels: Vec<&str> = m["reasoningLevels"].as_array().into_iter().flatten().filter_map(Json::as_str).collect();
            let reasoning = ["high", "medium"].into_iter().find(|level| levels.contains(level)).or(levels.first().copied());
            let id = m["id"].as_str().unwrap_or_default();
            json!({ "id": id, "label": m["label"].as_str().unwrap_or(id), "default": at == marked, "reasoning": reasoning })
        })
        .collect();
    Json::Array(models)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Utc};
    use zeron_proto::agent_ledger::{Attempt, CheckResult};

    fn at(secs: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_790_000_000 + secs, 0).unwrap()
    }

    fn task(id: &str, status: TaskStatus) -> Task {
        serde_json::from_value(json!({ "id": id, "title": format!("Task {id}"), "status": status, "createdAt": at(0), "updatedAt": at(0) }))
            .expect("a task")
    }

    fn attempt(chat: &str, ended: bool, passed: Option<bool>) -> Attempt {
        Attempt {
            chat_id: chat.into(),
            started_at: at(0),
            ended_at: ended.then(|| at(60)),
            outcome: None,
            check: passed.map(|passed| CheckResult {
                command: "cargo test".into(),
                cwd: "/w".into(),
                exit_code: Some(if passed { 0 } else { 1 }),
                passed,
                tail: String::new(),
                ran_at: at(60),
                duration_ms: 10,
            }),
        }
    }

    fn row(fields: Json) -> AgentRow {
        let mut row = json!({
            "id": "a",
            "name": "Ada",
            "deviceId": "mac",
            "chatId": "chat-a",
            "coordinator": { "harness": "mock", "sandbox": "workspace-write" },
            "createdAt": at(0),
        });
        for (key, value) in fields.as_object().unwrap() {
            row[key] = value.clone();
        }
        serde_json::from_value(row).expect("an AgentRow")
    }

    #[test]
    fn the_board_groups_tasks_into_non_empty_columns_in_order() {
        let tasks = vec![
            task("t-1", TaskStatus::Done),
            task("t-2", TaskStatus::Pending),
            task("t-3", TaskStatus::Running),
            task("t-4", TaskStatus::Review),
            task("t-5", TaskStatus::Verifying),
            task("t-6", TaskStatus::Pending),
        ];
        let board = board_value(&tasks);
        let columns: Vec<(&str, Vec<&str>)> = board
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["column"].as_str().unwrap(), c["tasks"].as_array().unwrap().iter().map(|t| t["id"].as_str().unwrap()).collect()))
            .collect();
        assert_eq!(
            columns,
            vec![("running", vec!["t-3"]), ("checking", vec!["t-4", "t-5"]), ("pending", vec!["t-2", "t-6"]), ("done", vec!["t-1"])]
        );
        // (Which of the two a card in the checking column is, and whether a
        // task can still be cancelled.)
        assert_eq!(board[1]["tasks"][0]["status"], "review");
        assert_eq!(board[1]["tasks"][0]["open"], true);
        assert_eq!(board[3]["tasks"][0]["open"], false);
        assert_eq!(board_value(&[]), json!([]));
    }

    #[test]
    fn task_cards_show_the_newest_check_and_the_live_worker() {
        let mut t = task("t-1", TaskStatus::Running);
        let card = |t: &Task| board_value(std::slice::from_ref(t))[0]["tasks"][0].clone();
        assert_eq!(card(&t)["check"], Json::Null);
        assert_eq!(card(&t)["chat"], Json::Null);
        assert_eq!(card(&t)["attempts"], 0);
        t.attempts = vec![attempt("w1", true, Some(false)), attempt("w2", false, None)];
        // (The failed first try: the second hasn't been checked yet.)
        assert_eq!(card(&t)["check"], "failed");
        assert_eq!(card(&t)["chat"], "w2");
        assert_eq!(card(&t)["live"], true);
        assert_eq!(card(&t)["attempts"], 2);
        t.attempts[1] = attempt("w2", true, Some(true));
        assert_eq!(card(&t)["check"], "passed");
        assert_eq!(card(&t)["chat"], "w2");
        assert_eq!(card(&t)["live"], false);
    }

    #[test]
    fn a_detail_says_the_board_and_the_memory_as_the_host_has_them() {
        let detail = json!({
            "ledger": { "tasks": [
                { "id": "t-1", "title": "One", "status": "running", "createdAt": at(0), "updatedAt": at(0) },
                { "id": "t-2", "title": "Two", "status": "a newer engine's", "createdAt": at(0), "updatedAt": at(0) },
            ], "nextId": 3 },
            "memoryFiles": ["MEMORY.md", "notes/plan.md"],
        });
        let (tasks, memory) = (tasks_of(&detail), memory_of(&detail));
        // (A task this build can't read is left out, the others still shown.)
        assert_eq!(tasks.len(), 1);
        let v = detail_value(Some(&tasks), &memory, false);
        assert_eq!(v["read"], true);
        assert_eq!(v["reachable"], true);
        assert_eq!(v["board"][0]["tasks"][0]["title"], "One");
        assert_eq!(v["memory"], json!(["MEMORY.md", "notes/plan.md"]));
        // Not read yet, from a host out of reach.
        let unread = detail_value(None, &[], true);
        assert_eq!(unread["read"], false);
        assert_eq!(unread["reachable"], false);
        assert_eq!(unread["board"], json!([]));
    }

    #[test]
    fn create_params_carry_the_form_and_target_only_a_remote_host() {
        let form = json!({
            "name": " Release ", "projects": ["s1"], "device": "mac", "harness": "mock", "model": "mock-1",
            "reasoning": "high", "autonomy": "cautious", "directive": "  ",
        });
        let params = create_params(&form, Some("mac")).unwrap();
        assert_eq!(params["name"], "Release");
        assert_eq!(params["spaceIds"], json!(["s1"]));
        assert_eq!(params["coordinator"]["harness"], "mock");
        assert_eq!(params["coordinator"]["model"], "mock-1");
        assert_eq!(params["coordinator"]["reasoning"], "high");
        assert_eq!(params["coordinator"]["sandbox"], "workspace-write");
        assert_eq!(params["autonomy"], "cautious");
        assert!(params.get("directive").is_none());
        assert!(params.get("icon").is_none());
        assert!(params.get("targetDeviceId").is_none());

        let form = json!({ "name": "Release", "projects": [], "device": "linux", "harness": "codex", "directive": "Ship it", "icon": "rocket", "tint": "teal" });
        let params = create_params(&form, Some("mac")).unwrap();
        assert_eq!(params["directive"], "Ship it");
        assert_eq!(params["icon"], "rocket");
        assert_eq!(params["tint"], "teal");
        assert_eq!(params["targetDeviceId"], "linux");
        // (No autonomy said: the registry's default.)
        assert_eq!(params["autonomy"], "pragmatic");
        assert_eq!(params["spaceIds"], json!([]));
        // The engine reads what's sent.
        let read: Result<ChatConfig, _> = serde_json::from_value(params["coordinator"].clone());
        assert!(read.is_ok());
    }

    #[test]
    fn the_form_needs_a_name_and_a_harness() {
        let form = |name: &str, harness: Option<&str>| json!({ "name": name, "harness": harness });
        assert_eq!(create_params(&form("  ", Some("mock")), None).unwrap_err(), "empty");
        assert_eq!(create_params(&form(&"x".repeat(61), Some("mock")), None).unwrap_err(), "long");
        assert_eq!(create_params(&form("Release", None), None).unwrap_err(), "harness");
        assert!(create_params(&form("Release", Some("mock")), None).is_ok());
    }

    #[test]
    fn a_settings_change_patches_only_what_it_names() {
        let now = row(json!({ "limits": { "width": 4, "attemptsPerTask": 3 } }));
        let sent = |change: Json| serde_json::to_value(patch_of(&change, &now).unwrap()).unwrap();
        assert_eq!(sent(json!({ "icon": "rocket" })), json!({ "icon": "rocket" }));
        assert_eq!(sent(json!({ "clear_icon": true })), json!({ "icon": null }));
        assert_eq!(sent(json!({ "tint": "teal" })), json!({ "tint": "teal" }));
        assert_eq!(sent(json!({ "clear_tint": true })), json!({ "tint": null }));
        assert_eq!(sent(json!({ "autonomy": "autonomous" })), json!({ "autonomy": "autonomous" }));
        assert_eq!(sent(json!({ "state": "paused" })), json!({ "state": "paused" }));
        assert_eq!(sent(json!({ "state": "archived" })), json!({ "state": "archived" }));
        // (A limit goes with the other one as it stands.)
        assert_eq!(sent(json!({ "width": 5 })), json!({ "limits": { "width": 5, "attemptsPerTask": 3 } }));
        assert_eq!(sent(json!({ "attempts": 2 })), json!({ "limits": { "width": 4, "attemptsPerTask": 2 } }));
        assert_eq!(patch_of(&json!({ "state": "asleep" }), &now).unwrap_err(), "state");
        assert_eq!(patch_of(&json!({ "autonomy": "reckless" }), &now).unwrap_err(), "autonomy");
    }

    #[test]
    fn limit_steppers_stay_in_bounds() {
        let now = row(json!({}));
        let limits = |change: Json| patch_of(&change, &now).unwrap().limits.unwrap();
        assert_eq!(limits(json!({ "width": 0 })).width, 1);
        assert_eq!(limits(json!({ "width": 5 })).width, 5);
        assert_eq!(limits(json!({ "width": 17 })).width, MAX_AGENT_WIDTH);
        assert_eq!(limits(json!({ "attempts": 0 })).attempts_per_task, 1);
        assert_eq!(limits(json!({ "attempts": 11 })).attempts_per_task, MAX_ATTEMPTS_PER_TASK);
    }

    #[test]
    fn a_row_says_its_settings() {
        let mut out = json!({});
        settings_into(
            &row(json!({ "icon": "rocket", "tint": "teal", "autonomy": "cautious", "limits": { "width": 2, "attemptsPerTask": 5 },
                "home": "/home/ada", "spaceIds": ["s1"] })),
            &mut out,
        );
        assert_eq!(
            out,
            json!({ "autonomy": "cautious", "width": 2, "attempts": 5, "home": "/home/ada", "icon": "rocket", "tint_key": "teal", "projects": ["s1"] })
        );
    }

    #[test]
    fn the_pickers_offer_every_icon_and_tint() {
        let v = look_value();
        assert_eq!(v["icons"].as_array().unwrap().len(), look::ICONS.len());
        assert_eq!(v["icons"][0], "bot");
        assert_eq!(v["tints"].as_array().unwrap().len(), look::TINTS.len());
        assert_eq!(v["tints"][0], json!({ "key": "red", "label": "Red", "color": "#e5484d" }));
        assert_eq!(v["max_width"], 16);
        assert_eq!(v["max_attempts"], 10);
        assert_eq!(v["max_name"], 60);
    }

    #[test]
    fn a_coordinator_is_offered_the_installed_harnesses_and_a_default_model() {
        let list = json!([
            { "id": "codex", "name": "Codex", "installed": true, "enabled": true },
            { "id": "cursor", "name": "Cursor", "installed": false },
            { "id": "grok", "name": "Grok", "installed": true, "enabled": false },
            { "id": "mock", "name": "Mock", "installed": true },
        ]);
        assert_eq!(harnesses_value(&list, false), json!([{ "id": "codex", "label": "Codex" }]));
        assert_eq!(harnesses_value(&list, true), json!([{ "id": "codex", "label": "Codex" }, { "id": "mock", "label": "Mock" }]));
        let models = models_value(&json!([
            { "id": "a", "label": "A", "reasoningLevels": ["low", "medium", "high", "xhigh"] },
            { "id": "b", "label": "B", "reasoningLevels": ["low", "medium"], "default": true },
            { "id": "c", "label": "C", "reasoningLevels": ["minimal", "low"] },
            { "id": "d", "label": "D" },
        ]));
        let said: Vec<(bool, &Json)> = models.as_array().unwrap().iter().map(|m| (m["default"].as_bool().unwrap(), &m["reasoning"])).collect();
        assert_eq!(said, vec![(false, &json!("high")), (true, &json!("medium")), (false, &json!("minimal")), (false, &Json::Null)]);
        // (None marked, an older engine's catalog: the first.)
        assert_eq!(models_value(&json!([{ "id": "a", "label": "A" }, { "id": "b", "label": "B" }]))[0]["default"], true);
    }
}
