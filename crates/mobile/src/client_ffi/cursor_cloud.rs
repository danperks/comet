//! Cursor Cloud and Grok Bots over FFI: the person's Cursor accounts (API
//! keys the edge holds, never returned), what Cursor holds for each, and
//! creating projects, agents and bots (`zeron_client::cursor_cloud`).
//!
//! The agents and bots themselves are ordinary rows: they list from
//! `workspace()` (chats / spaces carrying `provider`, and `bots`) and open
//! through `CoreClient::open_session` like any session.

use serde_json::{Map, Value};
use zeron_proto::cursor_cloud as cc;

use super::{BotRow, CoreClient, CoreError, CoreResult, on_runtime};

/// One Cursor API key's account. Never carries the key.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CursorCloudAccountInfo {
    /// The account's slot (`k…`), what every other call names it by.
    pub slot_id: String,
    pub label: Option<String>,
    pub email: Option<String>,
    /// The key's name at Cursor.
    pub api_key_name: Option<String>,
    /// What to call it: label, else email, else slot.
    pub display_name: String,
    pub created_at_ms: i64,
    pub last_sync_at_ms: Option<i64>,
    pub last_error: Option<String>,
    /// `encrypted` or `plaintext`.
    pub key_storage: Option<String>,
    pub projects: u32,
    pub agents: u32,
    pub bots: u32,
}

impl From<cc::CursorCloudAccountSummary> for CursorCloudAccountInfo {
    fn from(a: cc::CursorCloudAccountSummary) -> Self {
        Self {
            display_name: a.display_name().to_owned(),
            slot_id: a.slot_id,
            label: a.label,
            email: a.email,
            api_key_name: a.api_key_name,
            created_at_ms: a.created_at,
            last_sync_at_ms: a.last_sync_at,
            last_error: a.last_error,
            key_storage: a.key_storage,
            projects: a.synced.projects,
            agents: a.synced.agents,
            bots: a.synced.bots,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CursorCloudAccountsInfo {
    /// How many keys the edge keeps per person.
    pub max_accounts: u32,
    pub accounts: Vec<CursorCloudAccountInfo>,
}

impl From<cc::CursorCloudAccounts> for CursorCloudAccountsInfo {
    fn from(a: cc::CursorCloudAccounts) -> Self {
        Self {
            max_accounts: a.max_accounts,
            accounts: a.accounts.into_iter().map(Into::into).collect(),
        }
    }
}

/// One slot's sync: what Cursor holds, and what changed in the registry.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CursorCloudSyncResultInfo {
    pub slot_id: String,
    pub projects: u32,
    pub agents: u32,
    pub bots: u32,
    pub upserted: u32,
    pub deleted: u32,
    /// Set when the sync failed.
    pub error_code: Option<String>,
    pub error_message: Option<String>,
}

impl From<cc::CursorCloudSyncResult> for CursorCloudSyncResultInfo {
    fn from(r: cc::CursorCloudSyncResult) -> Self {
        let (error_code, error_message) = match r.error {
            Some(e) => (Some(e.code), Some(e.message)),
            None => (None, None),
        };
        Self {
            slot_id: r.slot_id,
            projects: r.projects,
            agents: r.agents,
            bots: r.bots,
            upserted: r.upserted,
            deleted: r.deleted,
            error_code,
            error_message,
        }
    }
}

/// `cursor_cloud_add_account`'s answer.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CursorCloudAddedAccountInfo {
    pub account: CursorCloudAccountInfo,
    /// The key was already added: nothing new.
    pub deduplicated: bool,
    /// The first sync of a new account.
    pub sync: Option<CursorCloudSyncResultInfo>,
}

impl From<cc::CursorCloudAddedAccount> for CursorCloudAddedAccountInfo {
    fn from(a: cc::CursorCloudAddedAccount) -> Self {
        Self {
            account: a.account.into(),
            deduplicated: a.deduplicated,
            sync: a.sync.map(Into::into),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CursorCloudRemovedInfo {
    pub removed: bool,
    /// Registry tombstones the edge still owes (its next sync retries them).
    pub tombstones_pending: u32,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct CursorCloudModelInfo {
    pub id: String,
    pub display_name: String,
    pub description: Option<String>,
}

impl From<cc::CursorCloudModel> for CursorCloudModelInfo {
    fn from(m: cc::CursorCloudModel) -> Self {
        Self {
            display_name: if m.display_name.is_empty() {
                m.id.clone()
            } else {
                m.display_name
            },
            id: m.id,
            description: m.description,
        }
    }
}

/// An environment's id and name; whatever else Cursor sent is `details_json`.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CursorCloudEnvironmentInfo {
    pub id: String,
    pub name: Option<String>,
    /// The environment's other fields, a JSON object.
    pub details_json: String,
}

impl From<cc::CursorCloudEnvironment> for CursorCloudEnvironmentInfo {
    fn from(e: cc::CursorCloudEnvironment) -> Self {
        Self {
            id: e.id,
            name: e.name,
            details_json: Value::Object(e.fields).to_string(),
        }
    }
}

/// One account's catalog (models or environments).
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct CursorCloudSlotModels {
    pub slot_id: String,
    pub label: Option<String>,
    pub email: Option<String>,
    pub models: Vec<CursorCloudModelInfo>,
    /// A cached copy: Cursor could not be reached.
    pub stale: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CursorCloudSlotEnvironments {
    pub slot_id: String,
    pub label: Option<String>,
    pub email: Option<String>,
    pub environments: Vec<CursorCloudEnvironmentInfo>,
    pub stale: bool,
    pub error: Option<String>,
}

/// A new Cursor project: its coordinator agent starts on `prompt`.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CursorCloudCreateProjectInput {
    /// Which account; the edge picks the only one when `None`.
    pub slot_id: Option<String>,
    pub name: Option<String>,
    pub prompt: Option<String>,
    /// A GitHub repository URL the project works on.
    pub repo_url: Option<String>,
    pub starting_ref: Option<String>,
    /// More create fields for Cursor, a JSON object.
    pub extra_json: Option<String>,
}

/// A standalone Cursor Cloud agent (it lands in the account's inbox).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CursorCloudCreateAgentInput {
    pub slot_id: Option<String>,
    pub name: Option<String>,
    pub prompt: Option<String>,
    /// One of the account's models (`cursor_cloud_models`).
    pub model_id: Option<String>,
    pub repo_url: Option<String>,
    pub starting_ref: Option<String>,
    /// More create fields for Cursor, a JSON object.
    pub extra_json: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CursorCloudCreateBotInput {
    pub slot_id: Option<String>,
    pub name: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CursorCloudRunInfo {
    pub id: String,
    pub status: String,
    pub active: bool,
}

impl From<cc::CursorCloudRun> for CursorCloudRunInfo {
    fn from(r: cc::CursorCloudRun) -> Self {
        Self {
            id: r.id,
            status: r.status,
            active: r.active,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CursorCloudCreatedProjectInfo {
    pub slot_id: String,
    pub project_id: String,
    pub name: Option<String>,
    pub url: Option<String>,
    /// The project's space (`cursor-proj:<slot>:<id>`).
    pub space_id: String,
    /// The coordinator's chat (`cursor-agent:…`), when it has one: open it.
    pub coordinator_chat_id: Option<String>,
    pub run: Option<CursorCloudRunInfo>,
    /// The rows reached the registry already (else the next sync brings them).
    pub synced: bool,
}

impl From<cc::CursorCloudCreatedProject> for CursorCloudCreatedProjectInfo {
    fn from(c: cc::CursorCloudCreatedProject) -> Self {
        Self {
            slot_id: c.slot_id,
            project_id: c.project.id,
            name: c.project.name,
            url: c.project.url,
            space_id: c.space_id,
            coordinator_chat_id: c.coordinator_chat_id,
            run: c.run.map(Into::into),
            synced: c.synced,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CursorCloudCreatedAgentInfo {
    pub slot_id: String,
    pub agent_id: String,
    pub name: Option<String>,
    pub url: Option<String>,
    /// The agent's chat (`cursor-agent:<slot>:<id>`): open it.
    pub chat_id: String,
    pub space_id: String,
    pub run: Option<CursorCloudRunInfo>,
    pub synced: bool,
}

impl From<cc::CursorCloudCreatedAgent> for CursorCloudCreatedAgentInfo {
    fn from(c: cc::CursorCloudCreatedAgent) -> Self {
        Self {
            slot_id: c.slot_id,
            agent_id: c.agent.id,
            name: c.agent.name,
            url: c.agent.url,
            chat_id: c.chat_id,
            space_id: c.space_id,
            run: c.run.map(Into::into),
            synced: c.synced,
        }
    }
}

/// A bot as the edge's `GET /bots` and `POST /bots` return it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CursorCloudBotInfo {
    /// The row id, `cursor-bot:<slot>:<sessionId>`: what `open_session` takes.
    pub id: String,
    pub slot_id: String,
    /// Cursor's session id.
    pub bot_id: String,
    pub name: String,
    pub description: Option<String>,
    pub provider: String,
    /// `idle` or `running`.
    pub status: String,
    pub account_email: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl From<cc::CursorCloudBotView> for CursorCloudBotInfo {
    fn from(b: cc::CursorCloudBotView) -> Self {
        Self {
            id: b.id,
            slot_id: b.slot_id,
            bot_id: b.bot_id,
            name: b.name,
            description: b.description,
            provider: b.provider,
            status: b.status,
            account_email: b.account_email,
            created_at_ms: b.created_at,
            updated_at_ms: b.updated_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CursorCloudCreatedBotInfo {
    pub bot: CursorCloudBotInfo,
    /// `false` when the session already existed.
    pub created: bool,
    /// The row reached the registry already (else the next sync brings it).
    pub synced: bool,
}

impl From<cc::CursorCloudCreatedBot> for CursorCloudCreatedBotInfo {
    fn from(c: cc::CursorCloudCreatedBot) -> Self {
        Self {
            bot: c.bot.into(),
            created: c.created,
            synced: c.synced,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CursorCloudBotRemovedInfo {
    pub removed: bool,
    /// Also deleted at Cursor.
    pub remote: bool,
    pub tombstone_pending: bool,
}

impl From<cc::CursorCloudBotRemoved> for CursorCloudBotRemovedInfo {
    fn from(r: cc::CursorCloudBotRemoved) -> Self {
        Self {
            removed: r.removed,
            remote: r.remote,
            tombstone_pending: r.tombstone_pending,
        }
    }
}

fn slot_catalog<T, U>(slot: cc::CursorCloudSlotCatalog<T>, map: impl Fn(T) -> U) -> (SlotHead, Vec<U>) {
    (
        SlotHead {
            slot_id: slot.slot_id,
            label: slot.label,
            email: slot.email,
            stale: slot.stale,
            error: slot.error.map(|e| {
                if e.message.is_empty() {
                    e.code
                } else {
                    e.message
                }
            }),
        },
        slot.items.into_iter().map(map).collect(),
    )
}

struct SlotHead {
    slot_id: String,
    label: Option<String>,
    email: Option<String>,
    stale: bool,
    error: Option<String>,
}

impl From<cc::CursorCloudSlotCatalog<cc::CursorCloudModel>> for CursorCloudSlotModels {
    fn from(slot: cc::CursorCloudSlotCatalog<cc::CursorCloudModel>) -> Self {
        let (head, models) = slot_catalog(slot, CursorCloudModelInfo::from);
        Self {
            slot_id: head.slot_id,
            label: head.label,
            email: head.email,
            models,
            stale: head.stale,
            error: head.error,
        }
    }
}

impl From<cc::CursorCloudSlotCatalog<cc::CursorCloudEnvironment>> for CursorCloudSlotEnvironments {
    fn from(slot: cc::CursorCloudSlotCatalog<cc::CursorCloudEnvironment>) -> Self {
        let (head, environments) = slot_catalog(slot, CursorCloudEnvironmentInfo::from);
        Self {
            slot_id: head.slot_id,
            label: head.label,
            email: head.email,
            environments,
            stale: head.stale,
            error: head.error,
        }
    }
}

/// The extra create fields: a JSON object, or nothing.
fn extra_fields(json: Option<&str>) -> CoreResult<Map<String, Value>> {
    let Some(json) = json.map(str::trim).filter(|j| !j.is_empty()) else {
        return Ok(Map::new());
    };
    match serde_json::from_str::<Value>(json) {
        Ok(Value::Object(fields)) => Ok(fields),
        _ => Err(CoreError::InvalidArgument {
            message: "the extra fields must be a JSON object".to_owned(),
        }),
    }
}

/// `repos: [{url, startingRef?}]`, Cursor's form, on top of the extra fields.
fn with_repo(
    mut fields: Map<String, Value>,
    repo_url: Option<String>,
    starting_ref: Option<String>,
) -> Map<String, Value> {
    let blank = |s: Option<String>| s.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    if let Some(url) = blank(repo_url) {
        let mut repo = Map::new();
        repo.insert("url".to_owned(), Value::String(url));
        if let Some(reference) = blank(starting_ref) {
            repo.insert("startingRef".to_owned(), Value::String(reference));
        }
        fields.insert("repos".to_owned(), Value::Array(vec![Value::Object(repo)]));
    }
    fields
}

fn blank_to_none(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

impl TryFrom<CursorCloudCreateProjectInput> for cc::CursorCloudCreateProject {
    type Error = CoreError;

    fn try_from(i: CursorCloudCreateProjectInput) -> CoreResult<Self> {
        Ok(Self {
            slot_id: blank_to_none(i.slot_id),
            name: blank_to_none(i.name),
            prompt: blank_to_none(i.prompt),
            fields: with_repo(extra_fields(i.extra_json.as_deref())?, i.repo_url, i.starting_ref),
        })
    }
}

impl TryFrom<CursorCloudCreateAgentInput> for cc::CursorCloudCreateAgent {
    type Error = CoreError;

    fn try_from(i: CursorCloudCreateAgentInput) -> CoreResult<Self> {
        Ok(Self {
            slot_id: blank_to_none(i.slot_id),
            name: blank_to_none(i.name),
            prompt: blank_to_none(i.prompt),
            model: blank_to_none(i.model_id).map(|id| serde_json::json!({ "id": id })),
            fields: with_repo(extra_fields(i.extra_json.as_deref())?, i.repo_url, i.starting_ref),
        })
    }
}

impl From<CursorCloudCreateBotInput> for cc::CursorCloudCreateBot {
    fn from(i: CursorCloudCreateBotInput) -> Self {
        Self {
            slot_id: blank_to_none(i.slot_id),
            name: i.name.trim().to_owned(),
            description: blank_to_none(i.description),
        }
    }
}

#[uniffi::export]
impl CoreClient {
    /// The person's Cursor accounts. An edge without Cursor Cloud errors.
    pub async fn cursor_cloud_accounts(&self) -> CoreResult<CursorCloudAccountsInfo> {
        let client = self.client.clone();
        on_runtime(async move { client.cursor_cloud_accounts().await })
            .await
            .map(Into::into)
    }

    /// Add an account by API key (`crsr_…`): the edge verifies it with
    /// Cursor, stores it encrypted, and syncs the account. The key is sent
    /// once and never read back.
    pub async fn cursor_cloud_add_account(
        &self,
        api_key: String,
        label: Option<String>,
    ) -> CoreResult<CursorCloudAddedAccountInfo> {
        let client = self.client.clone();
        on_runtime(async move {
            client
                .cursor_cloud_add_account(&api_key, blank_to_none(label).as_deref())
                .await
        })
        .await
        .map(Into::into)
    }

    /// Remove an account: its projects, agents and bots leave every device.
    pub async fn cursor_cloud_remove_account(
        &self,
        slot_id: String,
    ) -> CoreResult<CursorCloudRemovedInfo> {
        let client = self.client.clone();
        on_runtime(async move { client.cursor_cloud_remove_account(&slot_id).await })
            .await
            .map(|r| CursorCloudRemovedInfo {
                removed: r.removed,
                tombstones_pending: r.tombstones_pending,
            })
    }

    /// Re-read Cursor into the registry: one account (`slot_id`) or all.
    /// `force` re-pushes every row.
    pub async fn cursor_cloud_sync(
        &self,
        slot_id: Option<String>,
        force: bool,
    ) -> CoreResult<Vec<CursorCloudSyncResultInfo>> {
        let client = self.client.clone();
        on_runtime(async move { client.cursor_cloud_sync(slot_id.as_deref(), force).await })
            .await
            .map(|r| r.results.into_iter().map(Into::into).collect())
    }

    /// Models per account (`refresh` skips the edge's cache).
    pub async fn cursor_cloud_models(
        &self,
        slot_id: Option<String>,
        refresh: bool,
    ) -> CoreResult<Vec<CursorCloudSlotModels>> {
        let client = self.client.clone();
        on_runtime(async move { client.cursor_cloud_models(slot_id.as_deref(), refresh).await })
            .await
            .map(|c| c.slots.into_iter().map(Into::into).collect())
    }

    /// Cloud environments per account.
    pub async fn cursor_cloud_environments(
        &self,
        slot_id: Option<String>,
        refresh: bool,
    ) -> CoreResult<Vec<CursorCloudSlotEnvironments>> {
        let client = self.client.clone();
        on_runtime(async move {
            client
                .cursor_cloud_environments(slot_id.as_deref(), refresh)
                .await
        })
        .await
        .map(|c| c.slots.into_iter().map(Into::into).collect())
    }

    pub async fn cursor_cloud_create_project(
        &self,
        input: CursorCloudCreateProjectInput,
    ) -> CoreResult<CursorCloudCreatedProjectInfo> {
        let request: cc::CursorCloudCreateProject = input.try_into()?;
        let client = self.client.clone();
        on_runtime(async move { client.cursor_cloud_create_project(&request).await })
            .await
            .map(Into::into)
    }

    pub async fn cursor_cloud_create_agent(
        &self,
        input: CursorCloudCreateAgentInput,
    ) -> CoreResult<CursorCloudCreatedAgentInfo> {
        let request: cc::CursorCloudCreateAgent = input.try_into()?;
        let client = self.client.clone();
        on_runtime(async move { client.cursor_cloud_create_agent(&request).await })
            .await
            .map(Into::into)
    }

    /// The bots the edge holds for every account (the workspace's `bots` is
    /// the synced mirror of the same rows).
    pub async fn cursor_cloud_bots(&self) -> CoreResult<Vec<CursorCloudBotInfo>> {
        let client = self.client.clone();
        on_runtime(async move { client.cursor_cloud_bots().await })
            .await
            .map(|b| b.bots.into_iter().map(Into::into).collect())
    }

    pub async fn cursor_cloud_create_bot(
        &self,
        input: CursorCloudCreateBotInput,
    ) -> CoreResult<CursorCloudCreatedBotInfo> {
        let request: cc::CursorCloudCreateBot = input.into();
        let client = self.client.clone();
        on_runtime(async move { client.cursor_cloud_create_bot(&request).await })
            .await
            .map(Into::into)
    }

    /// Remove a bot (`slot_id` and `bot_id` as `CursorCloudBotInfo` /
    /// `BotRow.account_slot` + `bot_session_id` carry them); `remote`
    /// deletes it at Cursor too.
    pub async fn cursor_cloud_delete_bot(
        &self,
        slot_id: String,
        bot_id: String,
        remote: bool,
    ) -> CoreResult<CursorCloudBotRemovedInfo> {
        let client = self.client.clone();
        on_runtime(async move { client.cursor_cloud_delete_bot(&slot_id, &bot_id, remote).await })
            .await
            .map(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The registry's wire form (the edge writes it; timestamps are RFC 3339).
    fn bot() -> zeron_proto::Bot {
        serde_json::from_value(serde_json::json!({
            "id": "cursor-bot:k1:42",
            "name": "Triage",
            "description": "Sorts issues",
            "provider": cc::BOT_PROVIDER,
            "deviceId": "cursor-cloud:k1",
            "accountSlot": "k1",
            "accountEmail": "dan@example.com",
            "botSessionId": "42",
            "status": "running",
            "createdAt": "1970-01-01T00:00:01Z",
            "updatedAt": "1970-01-01T00:00:02.500Z",
        }))
        .unwrap()
    }

    #[test]
    fn cursor_rows_are_told_by_provider_or_host() {
        use super::super::types::is_cursor_cloud;
        assert!(is_cursor_cloud(Some(cc::PROVIDER), "cursor-cloud:k1"));
        assert!(is_cursor_cloud(None, "cursor-cloud:k1"), "the virtual host alone says it");
        assert!(is_cursor_cloud(Some(cc::PROVIDER), "mac"));
        assert!(!is_cursor_cloud(None, "mac"));
    }

    #[test]
    fn a_bot_row_carries_every_field() {
        let row = BotRow::from(&bot());
        assert_eq!(
            row,
            BotRow {
                id: "cursor-bot:k1:42".into(),
                name: "Triage".into(),
                description: Some("Sorts issues".into()),
                provider: "cursor-grokbot".into(),
                device_id: "cursor-cloud:k1".into(),
                account_slot: "k1".into(),
                account_email: Some("dan@example.com".into()),
                bot_session_id: "42".into(),
                status: "running".into(),
                created_at_ms: 1_000,
                updated_at_ms: 2_500,
            }
        );
    }

    #[test]
    fn an_account_names_itself_and_never_holds_a_key() {
        let account = cc::CursorCloudAccountSummary {
            slot_id: "k2".into(),
            label: Some("  ".into()),
            email: Some("a@b.c".into()),
            api_key_name: Some("laptop".into()),
            created_at: 5,
            last_sync_at: Some(9),
            last_error: Some("rate limited".into()),
            key_storage: Some("encrypted".into()),
            synced: cc::CursorCloudSyncedCounts {
                projects: 1,
                agents: 2,
                bots: 3,
            },
        };
        let info = CursorCloudAccountInfo::from(account);
        assert_eq!(info.display_name, "a@b.c");
        assert_eq!(info.last_sync_at_ms, Some(9));
        assert_eq!((info.projects, info.agents, info.bots), (1, 2, 3));
        assert!(!format!("{info:?}").contains("crsr_"));
    }

    #[test]
    fn a_failed_sync_surfaces_its_error() {
        let ok = CursorCloudSyncResultInfo::from(cc::CursorCloudSyncResult {
            slot_id: "k1".into(),
            agents: 4,
            upserted: 4,
            ..Default::default()
        });
        assert_eq!((ok.agents, ok.error_code), (4, None));
        let failed = CursorCloudSyncResultInfo::from(cc::CursorCloudSyncResult {
            slot_id: "k1".into(),
            error: Some(cc::CursorCloudError {
                code: "unauthorized".into(),
                message: "key revoked".into(),
            }),
            ..Default::default()
        });
        assert_eq!(failed.error_code.as_deref(), Some("unauthorized"));
        assert_eq!(failed.error_message.as_deref(), Some("key revoked"));
    }

    #[test]
    fn catalogs_flatten_per_account() {
        let models = CursorCloudSlotModels::from(cc::CursorCloudSlotCatalog {
            slot_id: "k1".into(),
            label: None,
            email: Some("a@b.c".into()),
            items: vec![
                cc::CursorCloudModel {
                    id: "composer-2".into(),
                    display_name: String::new(),
                    ..Default::default()
                },
                cc::CursorCloudModel {
                    id: "gpt-5".into(),
                    display_name: "GPT-5".into(),
                    ..Default::default()
                },
            ],
            fetched_at: None,
            stale: true,
            error: Some(cc::CursorCloudError {
                code: "upstream".into(),
                message: String::new(),
            }),
        });
        assert_eq!(models.models[0].display_name, "composer-2", "an unnamed model reads as its id");
        assert_eq!(models.models[1].display_name, "GPT-5");
        assert!(models.stale);
        assert_eq!(models.error.as_deref(), Some("upstream"), "a code stands in for a missing message");

        let mut fields = Map::new();
        fields.insert("repo".into(), "x/y".into());
        let envs = CursorCloudSlotEnvironments::from(cc::CursorCloudSlotCatalog {
            slot_id: "k1".into(),
            label: None,
            email: None,
            items: vec![cc::CursorCloudEnvironment {
                id: "env1".into(),
                name: Some("Default".into()),
                fields,
            }],
            fetched_at: None,
            stale: false,
            error: None,
        });
        assert_eq!(envs.environments[0].name.as_deref(), Some("Default"));
        assert_eq!(envs.environments[0].details_json, r#"{"repo":"x/y"}"#);
    }

    #[test]
    fn an_agent_input_becomes_cursors_create_body() {
        let request = cc::CursorCloudCreateAgent::try_from(CursorCloudCreateAgentInput {
            slot_id: Some(" ".into()),
            name: Some("Fix flake".into()),
            prompt: Some("Fix the flaky test".into()),
            model_id: Some("composer-2".into()),
            repo_url: Some("https://github.com/o/r".into()),
            starting_ref: Some("main".into()),
            extra_json: Some(r#"{"autoCreatePR":true}"#.into()),
        })
        .unwrap();
        assert_eq!(request.slot_id, None, "a blank slot lets the edge pick");
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({
                "name": "Fix flake",
                "prompt": "Fix the flaky test",
                "model": {"id": "composer-2"},
                "autoCreatePR": true,
                "repos": [{"url": "https://github.com/o/r", "startingRef": "main"}],
            })
        );
    }

    #[test]
    fn a_project_input_without_a_repo_sends_no_repos() {
        let request = cc::CursorCloudCreateProject::try_from(CursorCloudCreateProjectInput {
            slot_id: Some("k1".into()),
            name: Some("Web".into()),
            prompt: None,
            repo_url: None,
            starting_ref: Some("main".into()),
            extra_json: None,
        })
        .unwrap();
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({"slotId": "k1", "name": "Web"})
        );
    }

    #[test]
    fn extra_fields_must_be_an_object() {
        let err = cc::CursorCloudCreateProject::try_from(CursorCloudCreateProjectInput {
            slot_id: None,
            name: None,
            prompt: None,
            repo_url: None,
            starting_ref: None,
            extra_json: Some("[1]".into()),
        })
        .unwrap_err();
        assert!(matches!(err, CoreError::InvalidArgument { .. }));
    }

    #[test]
    fn a_bot_input_trims_its_name() {
        let request = cc::CursorCloudCreateBot::from(CursorCloudCreateBotInput {
            slot_id: None,
            name: "  Triage ".into(),
            description: Some("  ".into()),
        });
        assert_eq!(request.name, "Triage");
        assert_eq!(request.description, None);
    }

    #[test]
    fn a_created_bot_names_the_row_to_open() {
        let created = CursorCloudCreatedBotInfo::from(cc::CursorCloudCreatedBot {
            bot: cc::CursorCloudBotView {
                id: "cursor-bot:k1:42".into(),
                slot_id: "k1".into(),
                bot_id: "42".into(),
                name: "Triage".into(),
                ..Default::default()
            },
            created: true,
            synced: false,
        });
        assert_eq!(created.bot.id, "cursor-bot:k1:42");
        assert!(created.created && !created.synced);
    }
}
