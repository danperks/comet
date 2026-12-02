//! Cursor Cloud and Grok Bots through the edge (`edge/src/cursor-cloud/`).
//!
//! The edge keeps a person's Cursor API keys ("slots") in one Durable Object
//! per user, mirrors what those accounts hold into the registry (projects as
//! `spaces`, agents as `chats`, bots as `bots`), and serves
//! `/cursor-cloud/{orgId}/…`. No engine hosts any of it: every row names the
//! virtual device `cursor-cloud:<slot>`.
//!
//! This module is the wire contract, field for field (`rows.ts`, `paths.ts`,
//! `normalize.ts`, `account-do.ts`): ids and their parsing, and the typed
//! request / response / stream-frame shapes. Timestamps are epoch millis, as
//! the edge sends them. Responses are read leniently (every field the edge
//! may leave out has a default), since the edge and this build ship apart.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// `provider` of a project space and an agent chat.
pub const PROVIDER: &str = "cursor-cloud";
/// `provider` of a bot row.
pub const BOT_PROVIDER: &str = "cursor-grokbot";

/// Every Cursor Cloud row's `deviceId` starts with this; the slot follows.
pub const DEVICE_PREFIX: &str = "cursor-cloud:";
pub const PROJECT_SPACE_PREFIX: &str = "cursor-proj:";
pub const INBOX_SPACE_PREFIX: &str = "cursor-inbox:";
pub const AGENT_CHAT_PREFIX: &str = "cursor-agent:";
pub const BOT_ID_PREFIX: &str = "cursor-bot:";

/// The virtual host of a slot's rows.
pub fn device_id(slot: &str) -> String {
    format!("{DEVICE_PREFIX}{slot}")
}

/// Whether `device_id` is a Cursor Cloud virtual host: the edge owns the rows
/// on it, nothing dials it.
pub fn is_cursor_cloud_device(device_id: &str) -> bool {
    device_id.starts_with(DEVICE_PREFIX)
}

/// The slot a virtual host id names.
pub fn slot_of_device(device_id: &str) -> Option<&str> {
    device_id
        .strip_prefix(DEVICE_PREFIX)
        .filter(|slot| !slot.is_empty())
}

pub fn agent_chat_id(slot: &str, agent_id: &str) -> String {
    format!("{AGENT_CHAT_PREFIX}{slot}:{agent_id}")
}

pub fn bot_row_id(slot: &str, session_id: &str) -> String {
    format!("{BOT_ID_PREFIX}{slot}:{session_id}")
}

/// `(slot, agent id)` of a `cursor-agent:<slot>:<agentId>` chat id.
pub fn parse_agent_chat_id(chat_id: &str) -> Option<(&str, &str)> {
    let (slot, agent) = chat_id.strip_prefix(AGENT_CHAT_PREFIX)?.split_once(':')?;
    (!slot.is_empty() && !agent.is_empty()).then_some((slot, agent))
}

/// `(slot, bot session id)` of a `cursor-bot:<slot>:<sessionId>` row id.
pub fn parse_bot_id(id: &str) -> Option<(&str, &str)> {
    let (slot, session) = id.strip_prefix(BOT_ID_PREFIX)?.split_once(':')?;
    (!slot.is_empty() && !session.is_empty()).then_some((slot, session))
}

/// What a virtual session talks to on the edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CursorTarget {
    /// An agent chat: `/agents/{slot}/{agent_id}/…`.
    Agent { slot: String, agent_id: String },
    /// A bot: `/bots/{slot}/{bot_id}/…`.
    Bot { slot: String, bot_id: String },
}

impl CursorTarget {
    pub fn slot(&self) -> &str {
        match self {
            Self::Agent { slot, .. } | Self::Bot { slot, .. } => slot,
        }
    }

    /// The target of the session `id`: a `cursor-bot:` id is a bot; any other
    /// is an agent chat when its host is a Cursor Cloud device (its slot from
    /// the host, its agent from the chat's `cursor_agent_id`, else the id).
    pub fn of_session(
        id: &str,
        device_id: &str,
        cursor_slot: Option<&str>,
        cursor_agent_id: Option<&str>,
    ) -> Option<Self> {
        if let Some((slot, bot_id)) = parse_bot_id(id) {
            return Some(Self::Bot {
                slot: slot.to_owned(),
                bot_id: bot_id.to_owned(),
            });
        }
        if !is_cursor_cloud_device(device_id) {
            return None;
        }
        let from_id = parse_agent_chat_id(id);
        let slot = slot_of_device(device_id)
            .or(cursor_slot)
            .or(from_id.map(|(slot, _)| slot))?;
        let agent_id = cursor_agent_id.or(from_id.map(|(_, agent)| agent))?;
        Some(Self::Agent {
            slot: slot.to_owned(),
            agent_id: agent_id.to_owned(),
        })
    }
}

impl crate::Chat {
    /// The Cursor Cloud agent this chat mirrors, when it does.
    pub fn cursor_target(&self) -> Option<CursorTarget> {
        CursorTarget::of_session(
            &self.id,
            &self.device_id,
            self.cursor_account_slot.as_deref(),
            self.cursor_agent_id.as_deref(),
        )
    }
}

impl crate::Bot {
    pub fn cursor_target(&self) -> CursorTarget {
        CursorTarget::Bot {
            slot: self.account_slot.clone(),
            bot_id: self.bot_session_id.clone(),
        }
    }
}

// ── accounts & sync ─────────────────────────────────────────────────────────

/// `GET /accounts`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudAccounts {
    #[serde(default)]
    pub max_accounts: u32,
    #[serde(default)]
    pub accounts: Vec<CursorCloudAccountSummary>,
}

/// One Cursor API key's account, never carrying the key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudAccountSummary {
    pub slot_id: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub api_key_name: Option<String>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub last_sync_at: Option<i64>,
    #[serde(default)]
    pub last_error: Option<String>,
    /// `encrypted` or `plaintext`.
    #[serde(default)]
    pub key_storage: Option<String>,
    #[serde(default)]
    pub synced: CursorCloudSyncedCounts,
}

impl CursorCloudAccountSummary {
    /// What to call it: the label, else the email, else the slot.
    pub fn display_name(&self) -> &str {
        [self.label.as_deref(), self.email.as_deref()]
            .into_iter()
            .flatten()
            .find(|name| !name.trim().is_empty())
            .unwrap_or(&self.slot_id)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudSyncedCounts {
    #[serde(default)]
    pub projects: u32,
    #[serde(default)]
    pub agents: u32,
    #[serde(default)]
    pub bots: u32,
}

/// `POST /accounts` body.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudAddAccount {
    pub api_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl std::fmt::Debug for CursorCloudAddAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // (Never the key.)
        f.debug_struct("CursorCloudAddAccount")
            .field("api_key", &"…")
            .field("label", &self.label)
            .finish()
    }
}

/// `POST /accounts` response: 201 for a new key, 200 when it was already added.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudAddedAccount {
    pub account: CursorCloudAccountSummary,
    #[serde(default)]
    pub deduplicated: bool,
    /// The first sync of a new account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync: Option<CursorCloudSyncResult>,
}

/// `DELETE /accounts/{slot}` response.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudRemoved {
    #[serde(default)]
    pub removed: bool,
    /// Registry tombstones the edge still owes (retried by its next sync).
    #[serde(default)]
    pub tombstones_pending: u32,
}

/// `POST /sync` body: one slot (or all), re-pushing every row with `force`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudSyncRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub force: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudSyncResults {
    #[serde(default)]
    pub results: Vec<CursorCloudSyncResult>,
}

/// One slot's sync: what Cursor holds, and what changed in the registry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudSyncResult {
    pub slot_id: String,
    #[serde(default)]
    pub projects: u32,
    #[serde(default)]
    pub agents: u32,
    #[serde(default)]
    pub bots: u32,
    #[serde(default)]
    pub upserted: u32,
    #[serde(default)]
    pub deleted: u32,
    /// Set when the sync failed (the account's `last_error` says it too).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<CursorCloudError>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorCloudError {
    pub code: String,
    #[serde(default)]
    pub message: String,
}

// ── catalog ─────────────────────────────────────────────────────────────────

/// `GET /models` and `GET /environments`: one entry per account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudCatalog<T> {
    #[serde(default = "Vec::new")]
    pub slots: Vec<CursorCloudSlotCatalog<T>>,
}

impl<T> Default for CursorCloudCatalog<T> {
    fn default() -> Self {
        Self { slots: Vec::new() }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudSlotCatalog<T> {
    pub slot_id: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default = "Vec::new")]
    pub items: Vec<T>,
    #[serde(default)]
    pub fetched_at: Option<i64>,
    /// The items are a cached copy (Cursor could not be reached).
    #[serde(default)]
    pub stale: bool,
    #[serde(default)]
    pub error: Option<CursorCloudError>,
}

pub type CursorCloudModels = CursorCloudCatalog<CursorCloudModel>;
pub type CursorCloudEnvironments = CursorCloudCatalog<CursorCloudEnvironment>;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudModel {
    pub id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub parameters: Vec<Value>,
    #[serde(default)]
    pub variants: Vec<Value>,
}

/// An environment keeps whatever fields Cursor sent, under a stable `id`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CursorCloudEnvironment {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

// ── projects & agents ───────────────────────────────────────────────────────

/// `POST /projects` body. Cursor's own create-project fields ride `fields`
/// (the edge forwards them); `prompt` is the coordinator's first message.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudCreateProject {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

/// `POST /agents` body: a standalone agent (it lands in the account's inbox).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudCreateAgent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// `{id, params?}` of one of the account's models.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<Value>,
    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudRepo {
    pub url: String,
    #[serde(default)]
    pub starting_ref: Option<String>,
    #[serde(default)]
    pub pr_url: Option<String>,
}

/// An agent as the edge normalizes it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudAgent {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    /// `ACTIVE`, `IDLE` or `ARCHIVED`.
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub repos: Vec<CursorCloudRepo>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub latest_run_id: Option<String>,
}

/// A project as the edge normalizes it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudProject {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    /// `ACTIVE` or `ARCHIVED`.
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub coordinator_agent_id: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

/// A run of an agent: `CREATING` · `RUNNING` · `WAITING_FOR_BACKGROUND_WORK`
/// while it is `active`; `FINISHED` · `ERROR` · `CANCELLED` · `EXPIRED` after.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudRun {
    pub id: String,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub status: String,
    /// More output is still to come.
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub created_at: Option<i64>,
    #[serde(default)]
    pub updated_at: Option<i64>,
    #[serde(default)]
    pub duration_ms: Option<i64>,
    #[serde(default)]
    pub result: Option<String>,
    #[serde(default)]
    pub error: Option<CursorCloudError>,
}

/// `POST /projects` response (201).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudCreatedProject {
    pub slot_id: String,
    pub project: CursorCloudProject,
    #[serde(default)]
    pub run: Option<CursorCloudRun>,
    /// The `spaces` row the edge wrote: `cursor-proj:<slot>:<projectId>`.
    pub space_id: String,
    /// The coordinator's `chats` row, when it has one.
    #[serde(default)]
    pub coordinator_chat_id: Option<String>,
    /// Whether the rows reached the registry now (else the next sync does).
    #[serde(default)]
    pub synced: bool,
}

/// `POST /agents` response (201).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudCreatedAgent {
    pub slot_id: String,
    pub agent: CursorCloudAgent,
    #[serde(default)]
    pub run: Option<CursorCloudRun>,
    /// The `chats` row the edge wrote: `cursor-agent:<slot>:<agentId>`.
    pub chat_id: String,
    pub space_id: String,
    #[serde(default)]
    pub synced: bool,
}

// ── agent runtime ───────────────────────────────────────────────────────────

/// One transcript message, in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CursorCloudMessage {
    pub id: String,
    /// `user` or `assistant`.
    pub role: String,
    pub text: String,
}

impl CursorCloudMessage {
    pub fn is_user(&self) -> bool {
        self.role == "user"
    }
}

/// `GET /agents/{slot}/{agent}/transcript`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudTranscript {
    #[serde(default)]
    pub slot_id: String,
    #[serde(default)]
    pub agent_id: String,
    #[serde(default)]
    pub chat_id: String,
    /// The agent's lifecycle word, when Cursor answered for it.
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub messages: Vec<CursorCloudMessage>,
    /// Newest runs (for whether one is live).
    #[serde(default)]
    pub runs: Vec<CursorCloudRun>,
}

impl CursorCloudTranscript {
    /// The run still producing output, if one is.
    pub fn active_run(&self) -> Option<&CursorCloudRun> {
        self.runs.iter().find(|run| run.active)
    }
}

/// `POST …/send` body.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudSend {
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<Value>,
    /// `agent` or `plan`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
}

/// `POST …/send` response (201): the run the message started.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudSent {
    #[serde(default)]
    pub slot_id: String,
    #[serde(default)]
    pub agent_id: String,
    #[serde(default)]
    pub run: Option<CursorCloudRun>,
}

/// `POST …/steer` response: the message went into the live run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudSteered {
    #[serde(default)]
    pub run_id: String,
    #[serde(default)]
    pub delivery: String,
}

/// `POST …/cancel` response.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudCancelled {
    #[serde(default)]
    pub run_id: String,
    #[serde(default)]
    pub cancelled: bool,
}

/// One frame of `GET …/stream` (SSE), as the edge normalizes Cursor's: the
/// event name is `type`, the SSE `id` (the resume cursor) is `cursor`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum CursorCloudStreamFrame {
    #[serde(rename_all = "camelCase")]
    Status {
        #[serde(default)]
        agent_id: Option<String>,
        #[serde(default)]
        run_id: Option<String>,
        status: String,
        /// `starting` · `running` · `waiting` · `finished` · `error` ·
        /// `cancelled` · `expired` · `unknown`.
        #[serde(default)]
        state: String,
        #[serde(default)]
        cursor: Option<String>,
    },
    Assistant {
        text: String,
        #[serde(default)]
        cursor: Option<String>,
    },
    Thinking {
        text: String,
        #[serde(default)]
        cursor: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Tool {
        call_id: String,
        name: String,
        /// `running` or `completed`.
        #[serde(default)]
        status: String,
        #[serde(default)]
        target_agent_id: Option<String>,
        #[serde(default)]
        args: Option<Value>,
        #[serde(default)]
        result: Option<Value>,
        #[serde(default)]
        cursor: Option<String>,
    },
    Interaction {
        #[serde(default)]
        update: Value,
        #[serde(default)]
        cursor: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Result {
        #[serde(default)]
        run_id: Option<String>,
        status: String,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        duration_ms: Option<i64>,
        #[serde(default)]
        error: Option<CursorCloudError>,
        #[serde(default)]
        cursor: Option<String>,
    },
    Heartbeat {
        #[serde(default)]
        cursor: Option<String>,
    },
    Error {
        #[serde(default)]
        code: String,
        #[serde(default)]
        message: String,
        #[serde(default)]
        cursor: Option<String>,
    },
    Done {
        #[serde(default)]
        cursor: Option<String>,
    },
}

impl CursorCloudStreamFrame {
    /// The resume cursor this frame carries.
    pub fn cursor(&self) -> Option<&str> {
        match self {
            Self::Status { cursor, .. }
            | Self::Assistant { cursor, .. }
            | Self::Thinking { cursor, .. }
            | Self::Tool { cursor, .. }
            | Self::Interaction { cursor, .. }
            | Self::Result { cursor, .. }
            | Self::Heartbeat { cursor }
            | Self::Error { cursor, .. }
            | Self::Done { cursor } => cursor.as_deref(),
        }
    }
}

// ── bots ────────────────────────────────────────────────────────────────────

/// `POST /bots` body.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudCreateBot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_id: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// A bot as `GET /bots` and `POST /bots` return it (the registry row's
/// sibling: `id` is the row id, `bot_id` the session id the routes take).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudBotView {
    pub id: String,
    pub slot_id: String,
    pub bot_id: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub account_email: Option<String>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudBots {
    #[serde(default)]
    pub bots: Vec<CursorCloudBotView>,
}

/// `POST /bots` response: 201 for a new bot, 200 when the session existed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudCreatedBot {
    pub bot: CursorCloudBotView,
    #[serde(default)]
    pub created: bool,
    #[serde(default)]
    pub synced: bool,
}

/// `DELETE /bots/{slot}/{bot}` response.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudBotRemoved {
    #[serde(default)]
    pub removed: bool,
    /// Also deleted on Cursor's side (`?remote=1`).
    #[serde(default)]
    pub remote: bool,
    #[serde(default)]
    pub tombstone_pending: bool,
}

/// One bot entry. `seq` orders the transcript; `updated_seq` is what the
/// poll cursor advances on (an entry changes in place while it streams).
/// Both are decimal strings: sequence numbers exceed 2^53.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudBotEntry {
    pub seq: String,
    pub updated_seq: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub created_at: Option<i64>,
}

/// Where a bot's turn stands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudBotTurn {
    #[serde(default)]
    pub idle: bool,
    #[serde(default)]
    pub in_flight: bool,
    #[serde(default)]
    pub queued: u32,
    /// `idle`, `running` (a turn in flight) or `queued` (messages waiting).
    #[serde(default)]
    pub state: String,
}

impl CursorCloudBotTurn {
    /// Nothing more to poll for.
    pub fn is_idle(&self) -> bool {
        self.idle && !self.in_flight && self.queued == 0
    }
}

/// `GET /bots/{slot}/{bot}/entries`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudBotEntries {
    #[serde(default)]
    pub slot_id: String,
    #[serde(default)]
    pub bot_id: String,
    #[serde(default)]
    pub entries: Vec<CursorCloudBotEntry>,
    /// Pass back as `afterUpdatedSeq` to read what follows.
    #[serde(default)]
    pub cursor: String,
    #[serde(default)]
    pub turn: CursorCloudBotTurn,
}

/// `POST …/send` response (202).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorCloudBotSent {
    #[serde(default)]
    pub message_id: Option<String>,
    #[serde(default)]
    pub delivery: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip() {
        let chat = agent_chat_id("kabc123456", "bc-1.x_y");
        assert_eq!(parse_agent_chat_id(&chat), Some(("kabc123456", "bc-1.x_y")));
        let bot = bot_row_id("kabc123456", "9007199254740993");
        assert_eq!(parse_bot_id(&bot), Some(("kabc123456", "9007199254740993")));
        assert_eq!(parse_agent_chat_id("cursor-agent:only-slot"), None);
        assert_eq!(parse_bot_id("cursor-bot::5"), None);
        assert_eq!(slot_of_device(&device_id("kabc123456")), Some("kabc123456"));
        assert!(!is_cursor_cloud_device("cloud-1"));
        assert_eq!(slot_of_device("cursor-cloud:"), None);
    }

    #[test]
    fn a_session_names_its_target() {
        let agent = CursorTarget::of_session(
            "cursor-agent:kabc123456:bc-1",
            "cursor-cloud:kabc123456",
            None,
            None,
        );
        assert_eq!(
            agent,
            Some(CursorTarget::Agent {
                slot: "kabc123456".into(),
                agent_id: "bc-1".into()
            })
        );
        // The row's own fields win over the id's spelling.
        let by_field = CursorTarget::of_session(
            "cursor-inbox-chat",
            "cursor-cloud:kabc123456",
            Some("kother00000"),
            Some("bc-2"),
        );
        assert_eq!(
            by_field,
            Some(CursorTarget::Agent {
                slot: "kabc123456".into(),
                agent_id: "bc-2".into()
            })
        );
        let bot = CursorTarget::of_session("cursor-bot:kabc123456:77", "cursor-cloud:kabc123456", None, None);
        assert_eq!(
            bot,
            Some(CursorTarget::Bot {
                slot: "kabc123456".into(),
                bot_id: "77".into()
            })
        );
        // An ordinary chat, and a Cursor host with no agent to name.
        assert_eq!(CursorTarget::of_session("c1", "mac-1", None, None), None);
        assert_eq!(CursorTarget::of_session("c1", "cursor-cloud:kabc123456", None, None), None);
    }

    #[test]
    fn stream_frames_decode_as_the_edge_encodes_them() {
        let tool: CursorCloudStreamFrame = serde_json::from_str(
            r#"{"type":"tool","callId":"c1","name":"shell","status":"running","args":{"command":"ls"},"cursor":"7"}"#,
        )
        .unwrap();
        assert_eq!(tool.cursor(), Some("7"));
        assert!(matches!(tool, CursorCloudStreamFrame::Tool { ref name, .. } if name == "shell"));
        let status: CursorCloudStreamFrame =
            serde_json::from_str(r#"{"type":"status","runId":"r1","status":"RUNNING","state":"running"}"#).unwrap();
        assert!(matches!(status, CursorCloudStreamFrame::Status { ref state, .. } if state == "running"));
        let done: CursorCloudStreamFrame = serde_json::from_str(r#"{"type":"done"}"#).unwrap();
        assert_eq!(done.cursor(), None);
    }

    #[test]
    fn the_account_list_reads_what_the_edge_sends() {
        let accounts: CursorCloudAccounts = serde_json::from_str(
            r#"{"maxAccounts":16,"accounts":[{"slotId":"kabc123456","label":null,"email":"a@b.c","apiKeyName":"k",
                "createdAt":5,"lastSyncAt":null,"lastError":null,"keyStorage":"encrypted",
                "synced":{"projects":1,"agents":2,"bots":3}}]}"#,
        )
        .unwrap();
        assert_eq!(accounts.accounts[0].display_name(), "a@b.c");
        assert_eq!(accounts.accounts[0].synced.bots, 3);
    }

    #[test]
    fn cursor_metadata_is_invisible_on_ordinary_rows_and_survives_on_cursor_ones() {
        // Rows from before Cursor existed read, and write back unchanged.
        let old_chat: crate::Chat = serde_json::from_value(serde_json::json!({
            "id": "c1", "deviceId": "mac-1", "archived": false, "createdAt": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
        assert!(!old_chat.is_cursor_cloud());
        let written = serde_json::to_value(&old_chat).unwrap();
        for key in [
            "provider",
            "cursorAccountSlot",
            "cursorAgentId",
            "cursorProjectId",
            "cursorRole",
            "cursorStatus",
            "cursorUrl",
        ] {
            assert!(written.get(key).is_none(), "{key} must not appear on an ordinary chat");
        }
        let old_space: crate::Space = serde_json::from_value(serde_json::json!({
            "id": "s1", "deviceId": "mac-1", "path": "/w", "createdAt": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
        assert!(!old_space.is_cursor_cloud());
        assert!(
            serde_json::to_value(&old_space)
                .unwrap()
                .get("cursorCoordinatorAgentId")
                .is_none()
        );

        // A Cursor row keeps every stamp.
        let chat: crate::Chat = serde_json::from_value(serde_json::json!({
            "id": "cursor-agent:kabc123456:bc-1", "deviceId": "cursor-cloud:kabc123456",
            "archived": false, "createdAt": "2026-01-01T00:00:00Z",
            "provider": "cursor-cloud", "cursorAccountSlot": "kabc123456", "cursorAgentId": "bc-1",
            "cursorProjectId": "proj_1", "cursorRole": "worker", "cursorStatus": "ACTIVE",
            "cursorUrl": "https://cursor.com/agents/bc-1"
        }))
        .unwrap();
        assert!(chat.is_cursor_cloud());
        assert_eq!(
            chat.cursor_target(),
            Some(CursorTarget::Agent {
                slot: "kabc123456".into(),
                agent_id: "bc-1".into()
            })
        );
        let again: crate::Chat =
            serde_json::from_value(serde_json::to_value(&chat).unwrap()).unwrap();
        assert_eq!(again, chat);
    }

    #[test]
    fn the_api_key_never_prints() {
        let body = CursorCloudAddAccount {
            api_key: "crsr_secret".into(),
            label: None,
        };
        assert!(!format!("{body:?}").contains("secret"));
    }
}
