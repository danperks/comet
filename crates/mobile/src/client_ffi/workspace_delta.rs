//! The workspace as ids plus changed rows: what the Swift `AppModel` lifts
//! per revision instead of the whole [`super::WorkspaceSnapshot`].
//!
//! Lifting every list of full rows (each row sits in three or four lists)
//! on every revision was the largest idle cost left after the first energy
//! pass. The layout here names rows by id; `rows` carries only those whose
//! content changed after `since_revision` (or all of them on a cold start),
//! and the host fetches any id it still lacks with
//! [`CoreClient::session_rows`].

use std::collections::HashSet;
use std::sync::Arc;

use zeron_client as zc;

use super::{AgentRowView, BotRow, CoreClient, DeviceView, SessionRow};

fn ids(rows: &[Arc<zc::SessionRow>]) -> Vec<String> {
    rows.iter().map(|r| r.id.clone()).collect()
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct SectionIds {
    pub id: String,
    pub name: String,
    pub collapsed: bool,
    pub session_ids: Vec<String>,
}

/// [`super::FrontPage`] by id.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FrontPageIds {
    pub pinned: Vec<String>,
    pub sections: Vec<SectionIds>,
    pub recent: Vec<String>,
}

/// [`super::ProjectView`] with its sessions by id.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    pub path: String,
    pub color_index: u32,
    pub device_id: String,
    pub device_name: Option<String>,
    pub device_online: bool,
    pub is_cloud: bool,
    pub github_repo: Option<String>,
    pub git_detected: bool,
    pub created_at_ms: i64,
    /// `cursor-cloud` on a Cursor project or an account's inbox.
    pub provider: Option<String>,
    pub cursor_url: Option<String>,
    pub is_cursor_cloud: bool,
    pub group_key: String,
    pub group_name: String,
    pub indicator: super::ChatIndicator,
    pub unseen_count: u32,
    pub session_ids: Vec<String>,
}

impl From<&zc::ProjectView> for ProjectSummary {
    fn from(p: &zc::ProjectView) -> Self {
        Self {
            id: p.id.clone(),
            name: p.name.clone(),
            path: p.path.clone(),
            color_index: p.color_index,
            device_id: p.device_id.clone(),
            device_name: p.device_name.clone(),
            device_online: p.device_online,
            is_cloud: p.is_cloud,
            github_repo: p.github_repo.clone(),
            git_detected: p.git_detected,
            created_at_ms: p.created_at_ms,
            provider: p.provider.clone(),
            cursor_url: p.cursor_url.clone(),
            is_cursor_cloud: super::types::is_cursor_cloud(p.provider.as_deref(), &p.device_id),
            group_key: p.group_key.clone(),
            group_name: p.group_name.clone(),
            indicator: p.indicator.into(),
            unseen_count: p.unseen_count,
            session_ids: ids(&p.sessions),
        }
    }
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct PullRequestIds {
    pub open: Vec<String>,
    pub merged: Vec<String>,
    pub closed: Vec<String>,
}

/// One of [`CoreClient::session_groups`]'s groups, by id.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct SessionGroupIds {
    pub id: String,
    pub label: String,
    pub collapsed_by_default: bool,
    pub session_ids: Vec<String>,
}

/// Everything the workspace screens render, with rows by id, plus the rows
/// that changed since the revision the host last applied.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct WorkspaceDelta {
    pub revision: u64,
    pub computed_at_ms: i64,
    pub pins_ready: bool,
    pub synced: bool,
    pub front: FrontPageIds,
    pub projects: Vec<ProjectSummary>,
    pub projectless: Vec<String>,
    pub pull_requests: PullRequestIds,
    pub archived: Vec<String>,
    pub devices: Vec<DeviceView>,
    pub agents: Vec<AgentRowView>,
    /// Grok Bots mirrored from Cursor accounts, newest activity first.
    pub bots: Vec<BotRow>,
    /// The front page's recent sessions grouped as Organize/Sort say.
    pub groups: Vec<SessionGroupIds>,
    /// Rows newer than `since_revision`; every listed row when `full`.
    pub rows: Vec<SessionRow>,
    /// The host's `since_revision` was 0 or unknown: drop cached rows first.
    pub full: bool,
}

#[uniffi::export]
impl CoreClient {
    /// The workspace since `since_revision` (0 = everything). Rows not in
    /// `rows` but named by the layout are unchanged since then; fetch any
    /// the host does not hold with [`Self::session_rows`].
    pub fn workspace_delta(&self, since_revision: u64) -> WorkspaceDelta {
        let w = self.client.workspace();
        let full = since_revision == 0 || since_revision > w.revision;
        let groups: Vec<SessionGroupIds> = self
            .client
            .session_groups()
            .into_iter()
            .map(|group| SessionGroupIds {
                id: group.id,
                label: group.label,
                collapsed_by_default: group.collapsed_by_default,
                session_ids: ids(&group.sessions),
            })
            .collect();
        // Only rows some list shows: children and Agent coordinators are
        // read by id when a screen needs them.
        let listed: HashSet<&str> = w
            .front
            .pinned
            .iter()
            .chain(w.front.sections.iter().flat_map(|s| s.sessions.iter()))
            .chain(&w.front.recent)
            .chain(w.projects.iter().flat_map(|p| p.sessions.iter()))
            .chain(&w.archived)
            .map(|r| r.id.as_str())
            .collect();
        let rows: Vec<SessionRow> = w
            .rows_changed_since(since_revision)
            .filter(|r| listed.contains(r.id.as_str()))
            .map(|r| SessionRow::from(&**r))
            .collect();
        WorkspaceDelta {
            revision: w.revision,
            computed_at_ms: w.computed_at_ms,
            pins_ready: w.pins_ready,
            synced: w.synced,
            front: FrontPageIds {
                pinned: ids(&w.front.pinned),
                sections: w
                    .front
                    .sections
                    .iter()
                    .map(|s| SectionIds {
                        id: s.id.clone(),
                        name: s.name.clone(),
                        collapsed: s.collapsed,
                        session_ids: ids(&s.sessions),
                    })
                    .collect(),
                recent: ids(&w.front.recent),
            },
            projects: w.projects.iter().map(Into::into).collect(),
            projectless: ids(&w.projectless),
            pull_requests: PullRequestIds {
                open: ids(&w.pull_requests.open),
                merged: ids(&w.pull_requests.merged),
                closed: ids(&w.pull_requests.closed),
            },
            archived: ids(&w.archived),
            devices: w.devices.iter().map(Into::into).collect(),
            agents: w.agents.iter().map(|a| (&**a).into()).collect(),
            bots: w.bots.iter().map(Into::into).collect(),
            groups,
            rows,
            full,
        }
    }

    /// Rows by id (missing ids are skipped), for ids a delta's layout names
    /// that the host has not lifted yet.
    pub fn session_rows(&self, chat_ids: Vec<String>) -> Vec<SessionRow> {
        let w = self.client.workspace();
        chat_ids
            .iter()
            .filter_map(|id| w.session(id))
            .map(|r| SessionRow::from(&**r))
            .collect()
    }
}
