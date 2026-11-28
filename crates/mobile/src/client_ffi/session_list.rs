//! The account's session-list choices (`zc::session_list`), shared with the
//! desktop sidebar, and the recent sessions grouped by them.

use zeron_proto::session_list::{
    ResolvedSessionListDisplay, SessionListDisplay, SessionListOrganization, SessionListSort,
};

use super::types::rows;
use super::{CoreClient, CoreResult, SessionRow};

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ListOrganization {
    ByProject,
    ByDevice,
    InOneList,
    ByLastUpdated,
    ByCreated,
    ByStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ListSort {
    LastUpdated,
    Created,
}

/// Every choice, unwritten ones at the sidebar's defaults.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SessionListDisplayView {
    pub organization: ListOrganization,
    pub sort: ListSort,
    pub show_project_label: bool,
    pub show_machine_label: bool,
    pub title_first: bool,
    pub status_dot: bool,
    pub compact: bool,
    pub show_project_icon: bool,
    pub show_harness: bool,
    pub show_branch: bool,
    pub show_pull_request: bool,
    pub show_activity: bool,
    pub show_remote_icon: bool,
    pub show_side_chats: bool,
}

/// The choices to change; `None` leaves one as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct SessionListPatch {
    #[uniffi(default = None)]
    pub organization: Option<ListOrganization>,
    #[uniffi(default = None)]
    pub sort: Option<ListSort>,
    #[uniffi(default = None)]
    pub show_project_label: Option<bool>,
    #[uniffi(default = None)]
    pub show_machine_label: Option<bool>,
    #[uniffi(default = None)]
    pub title_first: Option<bool>,
    #[uniffi(default = None)]
    pub status_dot: Option<bool>,
    #[uniffi(default = None)]
    pub compact: Option<bool>,
    #[uniffi(default = None)]
    pub show_project_icon: Option<bool>,
    #[uniffi(default = None)]
    pub show_harness: Option<bool>,
    #[uniffi(default = None)]
    pub show_branch: Option<bool>,
    #[uniffi(default = None)]
    pub show_pull_request: Option<bool>,
    #[uniffi(default = None)]
    pub show_activity: Option<bool>,
    #[uniffi(default = None)]
    pub show_remote_icon: Option<bool>,
    #[uniffi(default = None)]
    pub show_side_chats: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct SessionGroupView {
    pub id: String,
    pub label: String,
    pub collapsed_by_default: bool,
    pub sessions: Vec<SessionRow>,
}

#[uniffi::export]
impl CoreClient {
    pub fn session_list_display(&self) -> SessionListDisplayView {
        self.client.session_list_display().into()
    }

    pub fn set_session_list_display(&self, patch: SessionListPatch) -> CoreResult<()> {
        Ok(self.client.set_session_list_display(&patch.into())?)
    }

    /// The front page's recent sessions, grouped and sorted as the account's
    /// Organize and Sort say.
    pub fn session_groups(&self) -> Vec<SessionGroupView> {
        self.client
            .session_groups()
            .into_iter()
            .map(|group| SessionGroupView {
                id: group.id,
                label: group.label,
                collapsed_by_default: group.collapsed_by_default,
                sessions: rows(&group.sessions),
            })
            .collect()
    }

    /// Direct side chats of `parent_id`, in the account's sort. Empty when
    /// Side chats is off, and only the ones that share the parent's archive
    /// state (active under an active session, archived under an archived one).
    pub fn side_chats(&self, parent_id: String) -> Vec<SessionRow> {
        rows(&self.client.side_chats(&parent_id))
    }
}

impl From<SessionListOrganization> for ListOrganization {
    fn from(o: SessionListOrganization) -> Self {
        match o {
            SessionListOrganization::ByProject => Self::ByProject,
            SessionListOrganization::ByDevice => Self::ByDevice,
            SessionListOrganization::InOneList => Self::InOneList,
            SessionListOrganization::ByLastUpdated => Self::ByLastUpdated,
            SessionListOrganization::ByCreated => Self::ByCreated,
            SessionListOrganization::ByStatus => Self::ByStatus,
        }
    }
}

impl From<ListOrganization> for SessionListOrganization {
    fn from(o: ListOrganization) -> Self {
        match o {
            ListOrganization::ByProject => Self::ByProject,
            ListOrganization::ByDevice => Self::ByDevice,
            ListOrganization::InOneList => Self::InOneList,
            ListOrganization::ByLastUpdated => Self::ByLastUpdated,
            ListOrganization::ByCreated => Self::ByCreated,
            ListOrganization::ByStatus => Self::ByStatus,
        }
    }
}

impl From<SessionListSort> for ListSort {
    fn from(s: SessionListSort) -> Self {
        match s {
            SessionListSort::LastUpdated => Self::LastUpdated,
            SessionListSort::Created => Self::Created,
        }
    }
}

impl From<ListSort> for SessionListSort {
    fn from(s: ListSort) -> Self {
        match s {
            ListSort::LastUpdated => Self::LastUpdated,
            ListSort::Created => Self::Created,
        }
    }
}

impl From<ResolvedSessionListDisplay> for SessionListDisplayView {
    fn from(d: ResolvedSessionListDisplay) -> Self {
        Self {
            organization: d.organization.into(),
            sort: d.sort.into(),
            show_project_label: d.show_project_label,
            show_machine_label: d.show_machine_label,
            title_first: d.title_first,
            status_dot: d.status_dot,
            compact: d.compact,
            show_project_icon: d.show_project_icon,
            show_harness: d.show_harness,
            show_branch: d.show_branch,
            show_pull_request: d.show_pull_request,
            show_activity: d.show_activity,
            show_remote_icon: d.show_remote_icon,
            show_side_chats: d.show_side_chats,
        }
    }
}

impl From<SessionListPatch> for SessionListDisplay {
    fn from(p: SessionListPatch) -> Self {
        Self {
            organization: p.organization.map(Into::into),
            sort: p.sort.map(Into::into),
            show_project_label: p.show_project_label,
            show_machine_label: p.show_machine_label,
            title_first: p.title_first,
            status_dot: p.status_dot,
            compact: p.compact,
            show_project_icon: p.show_project_icon,
            show_harness: p.show_harness,
            show_branch: p.show_branch,
            show_pull_request: p.show_pull_request,
            show_activity: p.show_activity,
            show_remote_icon: p.show_remote_icon,
            show_side_chats: p.show_side_chats,
        }
    }
}
