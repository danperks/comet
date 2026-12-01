//! Agents: long-lived orchestrators scoped to one or more projects
//! (docs/plans/2026-10-24-agents.md).
//!
//! An Agent is a registry row (synced to every device) naming its host
//! device, its projects, and its coordinator chat: one ordinary top-level chat
//! that runs for the Agent's whole life in the Agent's home folder on the
//! host, delegating work to side chats ("workers") in their own worktrees.
//! Memory, directives and the task ledger live in that folder, not in any
//! transcript, so the coordinator's context can be compacted (or its harness
//! session replaced) without losing what matters.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ChatConfig;

pub mod look;

/// How much an Agent may do without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Autonomy {
    /// Asks before starting each task and before any outward action.
    Cautious,
    /// Starts and steers its own workers; asks before merging or posting.
    #[default]
    Pragmatic,
    /// Also marks PRs ready and posts updates; still asks to merge.
    Autonomous,
}

impl Autonomy {
    pub fn label(self) -> &'static str {
        match self {
            Self::Cautious => "Cautious",
            Self::Pragmatic => "Pragmatic",
            Self::Autonomous => "Autonomous",
        }
    }
}

/// Lifecycle. A paused Agent keeps its memory and ledger but gets no
/// automatic wakes; an archived one is hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentState {
    #[default]
    Active,
    Paused,
    Archived,
}

/// Bounds on everything an Agent can repeat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentLimits {
    /// Workers running at once.
    pub width: u32,
    /// Worker attempts per task before it is marked blocked.
    pub attempts_per_task: u32,
}

impl Default for AgentLimits {
    fn default() -> Self {
        Self {
            width: 4,
            attempts_per_task: 3,
        }
    }
}

/// Upper bounds a client may set; beyond these the limit stops limiting.
pub const MAX_AGENT_WIDTH: u32 = 16;
pub const MAX_ATTEMPTS_PER_TASK: u32 = 10;
pub const MAX_AGENT_NAME_CHARS: usize = 60;

/// The registry row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRow {
    pub id: String,
    pub name: String,
    /// A [`look::ICONS`] name or free text (an emoji); `None` = initial.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// A [`look::TINTS`] key; `None` = the neutral tile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tint: Option<String>,
    /// Host device: the coordinator, home folder and ledger live here.
    pub device_id: String,
    /// Projects in scope (all on `device_id` in v1).
    #[serde(default)]
    pub space_ids: Vec<String>,
    /// The coordinator chat. Refresh replaces it and archives the previous
    /// one; the home folder, ledger, and memory stay.
    pub chat_id: String,
    /// Coordinator chats Refresh replaced. A message still addressed to one
    /// of these goes to `chat_id`. Persisted so a restart does not revive them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub previous_chat_ids: Vec<String>,
    pub coordinator: ChatConfig,
    /// Defaults for workers the coordinator starts; `None` = the
    /// coordinator's harness and model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_defaults: Option<ChatConfig>,
    #[serde(default)]
    pub autonomy: Autonomy,
    #[serde(default)]
    pub limits: AgentLimits,
    /// MCP server ids (Settings → MCP) the coordinator gets on every harness.
    #[serde(default)]
    pub connectors: Vec<String>,
    #[serde(default)]
    pub state: AgentState,
    /// Open `ask_human` prompts ("Needs you"; at most one, since a new
    /// prompt supersedes the last), published by the host so every device
    /// can badge the Agent without reading its inbox.
    #[serde(default)]
    pub open_questions: u32,
    /// The home folder on the host (display only; the host derives it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    /// Dense lexicographic sort key for synced Agent ordering (`None` = oldest
    /// first after keyed rows).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_key: Option<String>,
    pub created_at: DateTime<Utc>,
}

/// Synced display order for Agents: valid `order_key`s first lexicographically
/// (tie-breaking on `created_at`, then `id`), then keyless Agents by
/// `(created_at, id)`.
pub fn cmp_agent_order(a: &AgentRow, b: &AgentRow) -> std::cmp::Ordering {
    fn key_of(row: &AgentRow) -> Option<&str> {
        row.order_key
            .as_deref()
            .filter(|k| crate::valid_pin_order_key(k))
    }
    match (key_of(a), key_of(b)) {
        (Some(ka), Some(kb)) => ka
            .cmp(kb)
            .then_with(|| a.created_at.cmp(&b.created_at))
            .then_with(|| a.id.cmp(&b.id)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a
            .created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id)),
    }
}

/// Settings any device may change (LWW per field). `None` leaves a field.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `Some(None)` clears the icon.
    #[serde(with = "double_option", skip_serializing_if = "Option::is_none")]
    pub icon: Option<Option<String>>,
    /// `Some(None)` clears the tint.
    #[serde(with = "double_option", skip_serializing_if = "Option::is_none")]
    pub tint: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coordinator: Option<ChatConfig>,
    #[serde(with = "double_option", skip_serializing_if = "Option::is_none")]
    pub worker_defaults: Option<Option<ChatConfig>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub autonomy: Option<Autonomy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<AgentLimits>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connectors: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<AgentState>,
}

impl AgentPatch {
    /// Bound what a client sent. Errors name the field.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(name) = &self.name {
            validate_name(name)?;
        }
        if let Some(limits) = &self.limits {
            validate_limits(limits)?;
        }
        if let Some(Some(icon)) = &self.icon {
            look::validate_icon(icon)?;
        }
        if let Some(Some(tint)) = &self.tint {
            look::validate_tint(tint)?;
        }
        Ok(())
    }

    /// Fold onto `row`.
    pub fn apply(&self, row: &mut AgentRow) {
        if let Some(name) = &self.name {
            row.name = name.trim().to_owned();
        }
        if let Some(icon) = &self.icon {
            row.icon.clone_from(icon);
        }
        if let Some(tint) = &self.tint {
            row.tint.clone_from(tint);
        }
        if let Some(spaces) = &self.space_ids {
            row.space_ids.clone_from(spaces);
        }
        if let Some(config) = &self.coordinator {
            row.coordinator = config.clone();
        }
        if let Some(defaults) = &self.worker_defaults {
            row.worker_defaults.clone_from(defaults);
        }
        if let Some(autonomy) = self.autonomy {
            row.autonomy = autonomy;
        }
        if let Some(limits) = self.limits {
            row.limits = limits;
        }
        if let Some(connectors) = &self.connectors {
            row.connectors.clone_from(connectors);
        }
        if let Some(state) = self.state {
            row.state = state;
        }
    }
}

pub fn validate_name(name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("name is empty".into());
    }
    if name.chars().count() > MAX_AGENT_NAME_CHARS {
        return Err(format!(
            "name is longer than {MAX_AGENT_NAME_CHARS} characters"
        ));
    }
    if name.chars().any(char::is_control) {
        return Err("name contains control characters".into());
    }
    Ok(())
}

pub fn validate_limits(limits: &AgentLimits) -> Result<(), String> {
    if !(1..=MAX_AGENT_WIDTH).contains(&limits.width) {
        return Err(format!("width must be 1–{MAX_AGENT_WIDTH}"));
    }
    if !(1..=MAX_ATTEMPTS_PER_TASK).contains(&limits.attempts_per_task) {
        return Err(format!("attemptsPerTask must be 1–{MAX_ATTEMPTS_PER_TASK}"));
    }
    Ok(())
}

/// A decision the coordinator put to the user with `ask_human`: a question
/// and the options to pick from, shown in the coordinator chat at the tool
/// call. The Agent reads "Needs you" while one is open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboxItem {
    pub id: String,
    pub question: String,
    /// The choices; a typed answer is always allowed. Items written before
    /// options were required may have fewer than [`MIN_PROMPT_OPTIONS`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    /// Written by older engines; no longer set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    pub created_at: DateTime<Utc>,
    /// When it closed: answered, or superseded. Older clients read any value
    /// here as "no longer open".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// Why it closed without an answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded: Option<Superseded>,
}

/// What closed a prompt nobody answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Superseded {
    /// The user sent the coordinator a message after it was asked.
    Message,
    /// The coordinator asked something newer.
    Question,
    /// It had no options to choose between (asked by an older engine).
    NotAChoice,
    /// The coordinator chat it was asked in was replaced, so no chat shows it.
    Refreshed,
}

/// Where a prompt stands, as its card shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptState {
    Open,
    Answered(String),
    Superseded,
}

impl InboxItem {
    pub fn is_open(&self) -> bool {
        self.answered_at.is_none()
    }

    pub fn state(&self) -> PromptState {
        match (&self.answer, self.is_open()) {
            (_, true) => PromptState::Open,
            (Some(answer), false) if self.superseded.is_none() => {
                PromptState::Answered(answer.clone())
            }
            _ => PromptState::Superseded,
        }
    }
}

/// The inbox item behind an `ask_human` call in the coordinator's transcript:
/// by the id the call returned, or, when the transcript kept none, the
/// newest item asking the same question.
pub fn prompt_for<'a>(
    inbox: &'a [InboxItem],
    item_id: Option<&str>,
    question: &str,
) -> Option<&'a InboxItem> {
    match item_id {
        Some(id) => inbox.iter().find(|item| item.id == id),
        None => inbox
            .iter()
            .filter(|item| item.question == question)
            .max_by_key(|item| item.created_at),
    }
}

/// What an `ask_human` card in the coordinator's transcript shows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PromptCard {
    /// The call has not returned, or the host has not been read yet:
    /// nothing to press.
    Waiting,
    /// The user can answer it: `item_id` is what the answer names.
    Open { item_id: String },
    Answered(String),
    /// Closed without an answer, and why, as the card says it.
    Closed(&'static str),
}

/// A card's state from the Agent's inbox. `inbox` is `None` until the host
/// has been read; `pending` while the `ask_human` call is still running.
pub fn prompt_card(
    inbox: Option<&[InboxItem]>,
    item_id: Option<&str>,
    question: &str,
    pending: bool,
) -> PromptCard {
    const GONE: &str = "No longer open.";
    if pending {
        return PromptCard::Waiting;
    }
    let Some(inbox) = inbox else {
        return PromptCard::Waiting;
    };
    let Some(item) = prompt_for(inbox, item_id, question) else {
        return PromptCard::Closed(GONE);
    };
    match item.state() {
        PromptState::Open => PromptCard::Open {
            item_id: item.id.clone(),
        },
        PromptState::Answered(answer) => PromptCard::Answered(answer),
        PromptState::Superseded => PromptCard::Closed(match item.superseded {
            Some(Superseded::Message) => "Closed: you replied in the chat instead.",
            Some(Superseded::Question) => "Closed: replaced by a newer question.",
            _ => GONE,
        }),
    }
}

pub const MAX_QUESTION_CHARS: usize = 2_000;
/// A prompt is a choice: at least two options, few enough to read at once.
pub const MIN_PROMPT_OPTIONS: usize = 2;
pub const MAX_PROMPT_OPTIONS: usize = 4;
pub const MAX_OPTION_CHARS: usize = 200;

/// The options of an `ask_human` prompt, trimmed, or why they are not a
/// choice. The message is written for the agent that called the tool.
pub fn prompt_options(options: Vec<String>) -> Result<Vec<String>, String> {
    let mut kept: Vec<String> = Vec::new();
    for option in options {
        let option = option.trim();
        if !option.is_empty() && !kept.iter().any(|seen| seen == option) {
            kept.push(option.to_owned());
        }
    }
    if !(MIN_PROMPT_OPTIONS..=MAX_PROMPT_OPTIONS).contains(&kept.len()) {
        return Err(format!(
            "ask_human is for a choice between {MIN_PROMPT_OPTIONS}–{MAX_PROMPT_OPTIONS} different options. \
             For anything else, ask in a normal message and end your turn."
        ));
    }
    if kept.iter().any(|o| o.chars().count() > MAX_OPTION_CHARS) {
        return Err(format!(
            "an option is at most {MAX_OPTION_CHARS} characters; put the detail in the question"
        ));
    }
    Ok(kept)
}

/// Everything about one Agent that lives on its host: what the Agent view
/// shows beside the coordinator chat.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDetail {
    #[serde(default)]
    pub ledger: crate::agent_ledger::Ledger,
    #[serde(default)]
    pub inbox: Vec<InboxItem>,
    /// Memory files under the home folder (relative paths), for the Memory
    /// tab.
    #[serde(default)]
    pub memory_files: Vec<String>,
}

/// The brief a worker starts with: everything it knows about the task.
///
/// `on_device` is the device's name when the worker runs there without a
/// checkout. Absent means a fresh git worktree of the task's project.
pub fn worker_brief(
    agent: &AgentRow,
    task: &crate::agent_ledger::Task,
    home: &str,
    extra: Option<&str>,
    on_device: Option<&str>,
) -> String {
    let on_device = on_device.map(str::trim).filter(|device| !device.is_empty());
    let mut text = match on_device {
        Some(device) => format!(
            "You are a worker for {name}, a Zeron Agent, on one task. Your working directory is \
             on {device}. The project source is not on that machine. Do not clone or copy the \
             repo. Do the task with what is already installed there, and delete files you \
             created in the scratch folder before you finish.\n\n\
             Task {id}: {title}\n",
            name = agent.name,
            id = task.id,
            title = task.title,
        ),
        None => format!(
            "You are a worker for {name}, a Zeron Agent, on one task. Your working directory is a \
             fresh git worktree on its own branch; stay inside it.\n\n\
             Task {id}: {title}\n",
            name = agent.name,
            id = task.id,
            title = task.title,
        ),
    };
    if !task.brief.is_empty() {
        text.push_str(&format!("\n{}\n", task.brief));
    }
    if !task.acceptance.is_empty() {
        text.push_str(&format!("\nAcceptance:\n{}\n", task.acceptance));
    }
    if let Some(check) = &task.check {
        match on_device {
            Some(device) => text.push_str(&format!(
                "\nZeron will run this check in that folder on {device} when you finish: `{check}`. Make it pass.\n"
            )),
            None => text.push_str(&format!(
                "\nZeron will run this check in your worktree when you finish: `{check}`. Make it pass.\n"
            )),
        }
    }
    if !task.owned_paths.is_empty() {
        text.push_str(&format!(
            "\nExpected to change: {}. Ask before changing much outside these.\n",
            task.owned_paths.join(", ")
        ));
    }
    if let Some(extra) = extra.map(str::trim).filter(|e| !e.is_empty()) {
        text.push_str(&format!("\n{extra}\n"));
    }
    text.push_str(&format!(
        "\nContext the coordinator keeps (read-only for you): {home}/topics/ and {home}/directives.md.\n\n\
         Rules: make a focused change that follows the surrounding code's conventions; add or \
         update tests that fail without your change; build and test only what you touch; do not \
         push or open pull requests unless the brief says to. Commit your work on this branch \
         with a clear message.\n\n\
         When you finish, end your final message with a section \"## Report\": what changed, how \
         you tested it (commands and results), anything left, and anything you learned about the \
         codebase that the coordinator should remember. That message is delivered to the \
         coordinator automatically; do not call send_message to report completion.",
    ));
    text
}

/// The Agent whose coordinator is `chat_id`.
pub fn agent_for_chat<'a>(agents: &'a [AgentRow], chat_id: &str) -> Option<&'a AgentRow> {
    agents
        .iter()
        .find(|agent| agent.chat_id == chat_id && agent.state != AgentState::Archived)
}

/// Why `chat_id` coordinates no Agent although a row names it: its Agent is
/// archived, or Refresh replaced the chat. `None` for a chat no row names.
/// For the log of whoever asked ([`agent_for_chat`] said `None`).
pub fn former_coordinator(agents: &[AgentRow], chat_id: &str) -> Option<String> {
    agents.iter().find_map(|agent| {
        if agent.chat_id == chat_id {
            (agent.state == AgentState::Archived)
                .then(|| format!("Agent {:?} ({}) is archived", agent.name, agent.id))
        } else if agent.previous_chat_ids.iter().any(|id| id == chat_id) {
            Some(format!(
                "Agent {:?} ({}) was refreshed: its coordinator is now chat {}",
                agent.name, agent.id, agent.chat_id
            ))
        } else {
            None
        }
    })
}

/// `Option<Option<T>>` that tells "absent" from `null`.
mod double_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<T: Serialize, S: Serializer>(
        value: &Option<Option<T>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(inner) => inner.serialize(serializer),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Option<T>>, D::Error> {
        Option::<T>::deserialize(deserializer).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HarnessId, SandboxLevel};

    fn config() -> ChatConfig {
        ChatConfig {
            harness: HarnessId::Mock,
            model: None,
            reasoning: None,
            model_options: Default::default(),
            sandbox: SandboxLevel::WorkspaceWrite,
            access: Default::default(),
            plan: false,
        }
    }

    fn row() -> AgentRow {
        AgentRow {
            id: "agent-1".into(),
            name: "Zeron".into(),
            icon: None,
            tint: None,
            device_id: "dev".into(),
            space_ids: vec!["space-1".into()],
            chat_id: "chat-1".into(),
            coordinator: config(),
            worker_defaults: None,
            autonomy: Autonomy::default(),
            limits: AgentLimits::default(),
            connectors: Vec::new(),
            state: AgentState::Active,
            open_questions: 0,
            home: None,
            order_key: None,
            previous_chat_ids: Vec::new(),
            created_at: DateTime::from_timestamp(1_790_000_000, 0).unwrap(),
        }
    }

    #[test]
    fn patches_tell_absent_from_cleared() {
        let mut agent = row();
        agent.icon = Some("🤖".into());
        let keep: AgentPatch = serde_json::from_str(r#"{"name":" Ops "}"#).unwrap();
        keep.apply(&mut agent);
        assert_eq!(agent.name, "Ops");
        assert_eq!(agent.icon.as_deref(), Some("🤖"));
        let clear: AgentPatch = serde_json::from_str(r#"{"icon":null}"#).unwrap();
        clear.apply(&mut agent);
        assert_eq!(agent.icon, None);
        let tint: AgentPatch = serde_json::from_str(r#"{"tint":"teal"}"#).unwrap();
        tint.apply(&mut agent);
        assert_eq!(
            (agent.name.as_str(), agent.tint.as_deref()),
            ("Ops", Some("teal"))
        );
        let clear: AgentPatch = serde_json::from_str(r#"{"tint":null}"#).unwrap();
        clear.apply(&mut agent);
        assert_eq!(agent.tint, None);
    }

    #[test]
    fn limits_and_names_are_bounded() {
        assert!(validate_name("  ").is_err());
        assert!(validate_name(&"x".repeat(61)).is_err());
        assert!(validate_name("Release train").is_ok());
        assert!(
            validate_limits(&AgentLimits {
                width: 0,
                attempts_per_task: 3
            })
            .is_err()
        );
        assert!(validate_limits(&AgentLimits::default()).is_ok());
        let partial: AgentLimits = serde_json::from_str(r#"{"width":2}"#).unwrap();
        assert_eq!(partial.attempts_per_task, 3, "missing fields default");
    }

    #[test]
    fn a_prompt_is_a_choice_between_two_to_four_options() {
        let options = |items: &[&str]| items.iter().map(|o| (*o).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            prompt_options(options(&[" Merge ", "", "Wait", "Merge"])).unwrap(),
            ["Merge", "Wait"],
            "trimmed, blanks and repeats dropped"
        );
        for refused in [options(&[]), options(&["Only"]), options(&["a", "b", "c", "d", "e"])] {
            let err = prompt_options(refused).unwrap_err();
            assert!(err.contains("normal message"), "{err}");
        }
        assert!(prompt_options(options(&["ok", &"x".repeat(MAX_OPTION_CHARS + 1)])).is_err());
    }

    #[test]
    fn a_closed_prompt_is_answered_or_superseded() {
        let mut item: InboxItem = serde_json::from_str(
            r#"{"id":"q","question":"Merge?","options":["Yes","No"],"taskId":"t-1","createdAt":"2026-11-01T10:00:00Z"}"#,
        )
        .unwrap();
        assert_eq!(item.state(), PromptState::Open);
        item.answered_at = Some(item.created_at);
        item.superseded = Some(Superseded::Message);
        assert_eq!(item.state(), PromptState::Superseded);
        assert!(!item.is_open(), "older clients read answeredAt as closed");
        let wire = serde_json::to_value(&item).unwrap();
        assert_eq!(wire["superseded"], "message");
        item.superseded = None;
        item.answer = Some("Yes".into());
        assert_eq!(item.state(), PromptState::Answered("Yes".into()));

        // A card finds its item by id, or by question when it has no id.
        let mut again = item.clone();
        again.id = "q2".into();
        again.created_at += chrono::Duration::minutes(5);
        let inbox = [item, again];
        assert_eq!(prompt_for(&inbox, Some("q"), "Merge?").unwrap().id, "q");
        assert_eq!(prompt_for(&inbox, None, "Merge?").unwrap().id, "q2");
        assert!(prompt_for(&inbox, Some("gone"), "Merge?").is_none());
        assert!(prompt_for(&inbox, None, "Rebase?").is_none());
    }

    #[test]
    fn a_card_is_open_only_while_the_host_says_so() {
        let question = "Merge t-1 into main?";
        let item = |answer: Option<&str>, why: Option<Superseded>| {
            let mut item: InboxItem = serde_json::from_str(
                r#"{"id":"q-1","question":"Merge t-1 into main?","options":["Merge","Wait"],"createdAt":"2026-11-01T10:00:00Z"}"#,
            )
            .unwrap();
            if answer.is_some() || why.is_some() {
                item.answered_at = Some(item.created_at);
            }
            item.answer = answer.map(str::to_owned);
            item.superseded = why;
            item
        };
        let open = [item(None, None)];
        let is_open = PromptCard::Open { item_id: "q-1".into() };
        assert_eq!(prompt_card(None, Some("q-1"), question, false), PromptCard::Waiting);
        assert_eq!(prompt_card(Some(&open), None, question, true), PromptCard::Waiting);
        assert_eq!(prompt_card(Some(&open), Some("q-1"), question, false), is_open);
        // A transcript that kept no id still finds its prompt by the question.
        assert_eq!(prompt_card(Some(&open), None, question, false), is_open);
        assert_eq!(
            prompt_card(Some(&[item(Some("Wait"), None)]), Some("q-1"), question, false),
            PromptCard::Answered("Wait".into())
        );
        for (why, says) in [
            (Superseded::Message, "you replied in the chat"),
            (Superseded::Question, "a newer question"),
            (Superseded::Refreshed, "No longer open"),
            (Superseded::NotAChoice, "No longer open"),
        ] {
            let PromptCard::Closed(line) =
                prompt_card(Some(&[item(None, Some(why))]), Some("q-1"), question, false)
            else {
                panic!("{why:?} closes the card");
            };
            assert!(line.contains(says), "{why:?}: {line}");
        }
        // Not in the inbox at all: nothing to answer.
        assert!(matches!(
            prompt_card(Some(&open), Some("gone"), question, false),
            PromptCard::Closed(_)
        ));
    }

    #[test]
    fn a_worker_brief_names_the_check_and_the_report() {
        let mut ledger = crate::agent_ledger::Ledger::default();
        ledger
            .apply(
                crate::agent_ledger::LedgerOp::Create {
                    title: "Fix the parser".into(),
                    brief: "Quoted commas split fields.".into(),
                    acceptance: "CSV with quoted commas round-trips.".into(),
                    check: Some("cargo test -p parser".into()),
                    space_id: None,
                    depends_on: Vec::new(),
                    owned_paths: vec!["crates/parser".into()],
                },
                3,
                Utc::now(),
            )
            .unwrap();
        let brief = worker_brief(
            &row(),
            ledger.task("t-1").unwrap(),
            "/h",
            Some("Use the existing tokenizer."),
            None,
        );
        for needle in [
            "Task t-1: Fix the parser",
            "Quoted commas split fields.",
            "`cargo test -p parser`",
            "fresh git worktree",
            "in your worktree",
            "crates/parser",
            "Use the existing tokenizer.",
            "## Report",
            "/h/topics/",
        ] {
            assert!(brief.contains(needle), "{needle}: {brief}");
        }
    }

    #[test]
    fn a_device_targeted_worker_brief_does_not_promise_a_worktree() {
        let mut ledger = crate::agent_ledger::Ledger::default();
        ledger
            .apply(
                crate::agent_ledger::LedgerOp::Create {
                    title: "Restart the service".into(),
                    brief: "The binary is already installed.".into(),
                    acceptance: "The health check exits 0.".into(),
                    check: Some("systemctl is-active svc".into()),
                    space_id: None,
                    depends_on: Vec::new(),
                    owned_paths: Vec::new(),
                },
                3,
                Utc::now(),
            )
            .unwrap();
        let brief = worker_brief(
            &row(),
            ledger.task("t-1").unwrap(),
            "/h",
            None,
            Some("Worker"),
        );
        for needle in [
            "Your working directory is on Worker",
            "The project source is not on that machine",
            "Do not clone or copy the repo",
            "what is already installed there",
            "delete files you created in the scratch folder",
            "in that folder on Worker",
            "`systemctl is-active svc`",
            "## Report",
        ] {
            assert!(brief.contains(needle), "{needle}: {brief}");
        }
        assert!(!brief.contains("fresh git worktree"), "{brief}");
        assert!(!brief.contains("in your worktree"), "{brief}");
    }

    #[test]
    fn the_coordinator_chat_finds_its_agent() {
        let mut archived = row();
        archived.id = "agent-2".into();
        archived.chat_id = "chat-2".into();
        archived.state = AgentState::Archived;
        let agents = vec![row(), archived];
        assert_eq!(
            agent_for_chat(&agents, "chat-1").map(|a| a.id.as_str()),
            Some("agent-1")
        );
        assert!(agent_for_chat(&agents, "chat-2").is_none(), "archived");
        assert!(agent_for_chat(&agents, "chat-3").is_none());
    }

    #[test]
    fn a_chat_that_used_to_coordinate_an_agent_is_told_why_it_no_longer_does() {
        let mut archived = row();
        archived.id = "agent-2".into();
        archived.chat_id = "chat-2".into();
        archived.state = AgentState::Archived;
        let mut refreshed = row();
        refreshed.previous_chat_ids = vec!["chat-0".into()];
        let agents = vec![refreshed, archived];
        let why = former_coordinator(&agents, "chat-2").expect("archived");
        assert!(why.contains("agent-2") && why.contains("archived"), "{why}");
        let why = former_coordinator(&agents, "chat-0").expect("refreshed away");
        assert!(why.contains("agent-1") && why.contains("chat-1"), "{why}");
        assert_eq!(former_coordinator(&agents, "chat-1"), None, "the coordinator");
        assert_eq!(former_coordinator(&agents, "chat-3"), None, "an ordinary chat");
    }

    #[test]
    fn cmp_agent_order_sorts_valid_keys_before_keyless_and_ties_by_created_then_id() {
        let make = |id: &str, secs: i64, key: Option<&str>| {
            let mut a = row();
            a.id = id.into();
            a.created_at = DateTime::from_timestamp(1_790_000_000 + secs, 0).unwrap();
            a.order_key = key.map(str::to_owned);
            a
        };
        let mut list = vec![
            make("keyless-b", 10, None),
            make("invalid-key", 5, Some("80")), // ends with '0' -> invalid
            make("keyless-a", 10, None),
            make("k-second", 1, Some("9")),
            make("k-first-later", 20, Some("4")),
            make("k-first-earlier", 10, Some("4")),
        ];
        list.sort_by(cmp_agent_order);
        let ids: Vec<&str> = list.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "k-first-earlier",
                "k-first-later",
                "k-second",
                "invalid-key",
                "keyless-a",
                "keyless-b",
            ]
        );
        // CamelCase wire format & skip_serializing_if = Option::is_none.
        let none_json = serde_json::to_value(&make("a", 0, None)).unwrap();
        assert!(none_json.get("orderKey").is_none());
        let some_json = serde_json::to_value(&make("a", 0, Some("8"))).unwrap();
        assert_eq!(some_json["orderKey"], "8");
        let parsed: AgentRow = serde_json::from_value(some_json).unwrap();
        assert_eq!(parsed.order_key.as_deref(), Some("8"));
    }
}
