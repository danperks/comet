//! The session list as the account wants it drawn: the synced
//! `preferences/sessionList` choices (`zeron_proto::session_list`), and the
//! recent sessions grouped and ordered by its Organize and Sort, the way the
//! desktop sidebar groups them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Local, TimeZone};
use zeron_doc::RegistryDoc;
use zeron_proto::session_list::{
    ResolvedSessionListDisplay, SessionBucket, SessionListDisplay, SessionListOrganization,
    SessionListSort,
};

use crate::error::Result;
use crate::{Client, SessionRow, lock};

/// One group of the recent list, in display order.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionGroup {
    /// Stable across launches: `device:…`, `project:…`, `updated:today`, …
    pub id: String,
    pub label: String,
    /// Starts folded until the user opens it (Last updated's older buckets).
    pub collapsed_by_default: bool,
    pub sessions: Vec<Arc<SessionRow>>,
}

impl Client {
    /// The account's choices, unwritten ones at the sidebar's defaults.
    pub fn session_list_display(&self) -> ResolvedSessionListDisplay {
        self.inner
            .workspace
            .mutate(|doc| doc.session_list_display())
            .resolved()
    }

    /// Write the choices in `patch` that differ from the account's.
    pub fn set_session_list_display(&self, patch: &SessionListDisplay) -> Result<()> {
        self.inner
            .registry_write(|doc| Ok(doc.set_session_list_display(patch)))?;
        Ok(())
    }

    /// The front page's recent sessions, grouped and sorted.
    pub fn session_groups(&self) -> Vec<SessionGroup> {
        group_sessions(
            &self.workspace().front.recent,
            &self.session_list_display(),
            &Local::now(),
        )
    }

    /// Side chats drawn under `parent_id`. Empty when the account has Side
    /// chats off. Archived children stay with an archived parent.
    pub fn side_chats(&self, parent_id: &str) -> Vec<Arc<SessionRow>> {
        let display = self.session_list_display();
        if !display.show_side_chats {
            return Vec::new();
        }
        let workspace = self.workspace();
        let parent_archived = workspace.session(parent_id).is_some_and(|row| row.archived);
        select_side_chats(workspace.children(parent_id), parent_archived, display.sort)
    }
}

/// Direct children that belong under a parent, in the list's sort.
pub fn select_side_chats(
    children: &[Arc<SessionRow>],
    parent_archived: bool,
    sort: SessionListSort,
) -> Vec<Arc<SessionRow>> {
    let mut rows: Vec<Arc<SessionRow>> = children
        .iter()
        .filter(|row| {
            row.archived == parent_archived && !zeron_proto::voice::is_orchestrator_chat(&row.id)
        })
        .cloned()
        .collect();
    match sort {
        SessionListSort::LastUpdated => rows.sort_by(|a, b| {
            b.last_activity_ms
                .cmp(&a.last_activity_ms)
                .then_with(|| a.id.cmp(&b.id))
        }),
        SessionListSort::Created => rows.sort_by(|a, b| {
            b.created_at_ms
                .cmp(&a.created_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        }),
    }
    rows
}

/// The last choices a snapshot was derived under: a change to them alone is
/// still a change worth a new revision (rows do not move, the list does).
#[derive(Debug, Default)]
pub(crate) struct SeenDisplay(Mutex<SessionListDisplay>);

impl SeenDisplay {
    pub(crate) fn moved(&self, doc: &Mutex<RegistryDoc>) -> bool {
        let current = lock(doc).session_list_display();
        let mut seen = lock(&self.0);
        let moved = *seen != current;
        *seen = current;
        moved
    }
}

pub fn group_sessions<Tz: TimeZone>(
    rows: &[Arc<SessionRow>],
    display: &ResolvedSessionListDisplay,
    now: &DateTime<Tz>,
) -> Vec<SessionGroup> {
    let mut rows = rows.to_vec();
    match display.sort {
        SessionListSort::LastUpdated => rows.sort_by_key(|r| std::cmp::Reverse(r.last_activity_ms)),
        SessionListSort::Created => rows.sort_by_key(|r| std::cmp::Reverse(r.created_at_ms)),
    }
    let organization = display.organization;
    let bucket = |row: &SessionRow| -> Option<SessionBucket> {
        let at = |ms: i64| now.timezone().timestamp_millis_opt(ms).single();
        match organization {
            SessionListOrganization::ByLastUpdated => {
                Some(SessionBucket::by_age(&at(row.last_activity_ms)?, now))
            }
            SessionListOrganization::ByCreated => {
                Some(SessionBucket::by_age(&at(row.created_at_ms)?, now))
            }
            SessionListOrganization::ByStatus => Some(SessionBucket::by_status(row.indicator)),
            _ => None,
        }
    };
    let prefix = match organization {
        SessionListOrganization::ByLastUpdated => "updated",
        SessionListOrganization::ByCreated => "created",
        SessionListOrganization::ByStatus => "status",
        SessionListOrganization::ByDevice => "device",
        SessionListOrganization::ByProject => "project",
        SessionListOrganization::InOneList => "recent",
    };
    let mut groups: Vec<(Option<SessionBucket>, SessionGroup)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for row in rows {
        let (key, label, bucket) = match organization {
            SessionListOrganization::InOneList => ("recent".to_owned(), "Recent".to_owned(), None),
            SessionListOrganization::ByDevice => (
                format!("device:{}", row.device_id),
                row.device_name
                    .clone()
                    .unwrap_or_else(|| "Unknown device".into()),
                None,
            ),
            SessionListOrganization::ByProject => match &row.project {
                Some(project) => (
                    format!("project:{}", project.id),
                    project.name.clone(),
                    None,
                ),
                None => ("project:none".to_owned(), "No project".to_owned(), None),
            },
            _ => {
                let bucket = bucket(&row).unwrap_or(SessionBucket::Older);
                (
                    format!("{prefix}:{}", bucket.key()),
                    bucket.label().to_owned(),
                    Some(bucket),
                )
            }
        };
        let at = *index.entry(key.clone()).or_insert_with(|| {
            groups.push((
                bucket,
                SessionGroup {
                    collapsed_by_default: bucket
                        .is_some_and(|b| b.collapsed_by_default(organization)),
                    id: key,
                    label,
                    sessions: Vec::new(),
                },
            ));
            groups.len() - 1
        });
        groups[at].1.sessions.push(row);
    }
    // Buckets keep their fixed order; named groups follow their newest row.
    groups.sort_by_key(|(bucket, _)| bucket.map_or(0, SessionBucket::rank));
    groups.into_iter().map(|(_, group)| group).collect()
}

#[cfg(test)]
mod tests {
    use chrono::{FixedOffset, TimeDelta};
    use zeron_proto::ChatIndicator;

    use super::*;

    fn row(id: &str, device: &str, active_ms: i64, created_ms: i64) -> Arc<SessionRow> {
        Arc::new(SessionRow {
            id: id.into(),
            revision: 0,
            title: id.into(),
            has_title: true,
            preview: None,
            activity: None,
            project: None,
            device_id: device.into(),
            device_name: Some(device.to_uppercase()),
            device_online: true,
            is_cloud: false,
            harness: None,
            harness_label: None,
            model: None,
            model_label: None,
            reasoning: None,
            branch: None,
            cwd: None,
            indicator: ChatIndicator::Idle,
            host_indicator: ChatIndicator::Idle,
            working_since_ms: None,
            last_activity_ms: active_ms,
            time_label: String::new(),
            created_at_ms: created_ms,
            unseen: false,
            archived: false,
            pinned: false,
            section_id: None,
            pull_request: None,
            send_state: None,
            parent_chat_id: None,
            delegated: false,
            waiting_on: Vec::new(),
            waiting_since_ms: None,
            child_asks: false,
            room_gen: 2,
            sleep_until_ms: None,
            waits_on_process: false,
            woke_at_ms: None,
            provider: None,
            cursor_url: None,
        })
    }

    fn ids(groups: &[SessionGroup]) -> Vec<(String, Vec<String>)> {
        groups
            .iter()
            .map(|g| {
                (
                    g.id.clone(),
                    g.sessions.iter().map(|s| s.id.clone()).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn last_updated_buckets_by_calendar_day_and_folds_the_old_ones() {
        let tz = FixedOffset::east_opt(0).unwrap();
        let now = tz.with_ymd_and_hms(2026, 10, 15, 12, 0, 0).unwrap();
        let ms = |delta: TimeDelta| (now - delta).timestamp_millis();
        let rows = [
            row("old", "mac", ms(TimeDelta::days(30)), 0),
            row("today", "mac", ms(TimeDelta::hours(1)), 0),
            row("week", "srv", ms(TimeDelta::days(3)), 0),
            row("yesterday", "mac", ms(TimeDelta::days(1)), 0),
        ];
        let display = ResolvedSessionListDisplay {
            organization: SessionListOrganization::ByLastUpdated,
            ..Default::default()
        };
        let groups = group_sessions(&rows, &display, &now);
        assert_eq!(
            ids(&groups),
            [
                ("updated:today".into(), vec!["today".into()]),
                ("updated:yesterday".into(), vec!["yesterday".into()]),
                ("updated:last-7-days".into(), vec!["week".into()]),
                ("updated:older".into(), vec!["old".into()]),
            ]
        );
        assert_eq!(
            groups
                .iter()
                .map(|g| g.collapsed_by_default)
                .collect::<Vec<_>>(),
            [false, false, true, true]
        );
        assert_eq!(groups[2].label, "Last 7 days");
    }

    #[test]
    fn devices_group_in_order_of_their_newest_session_and_sort_applies_inside() {
        let now = FixedOffset::east_opt(0)
            .unwrap()
            .with_ymd_and_hms(2026, 10, 15, 12, 0, 0)
            .unwrap();
        let rows = [
            row("a", "mac", 30, 1),
            row("b", "srv", 20, 3),
            row("c", "mac", 10, 2),
        ];
        let by_device = ResolvedSessionListDisplay {
            organization: SessionListOrganization::ByDevice,
            ..Default::default()
        };
        assert_eq!(
            ids(&group_sessions(&rows, &by_device, &now)),
            [
                ("device:mac".into(), vec!["a".into(), "c".into()]),
                ("device:srv".into(), vec!["b".into()]),
            ]
        );
        let created = ResolvedSessionListDisplay {
            sort: SessionListSort::Created,
            ..Default::default()
        };
        assert_eq!(
            ids(&group_sessions(&rows, &created, &now)),
            [("recent".into(), vec!["b".into(), "c".into(), "a".into()])]
        );
    }

    fn child(id: &str, active: i64, created: i64, archived: bool) -> Arc<SessionRow> {
        let mut row = (*row(id, "mac", active, created)).clone();
        row.parent_chat_id = Some("main".into());
        row.archived = archived;
        Arc::new(row)
    }

    #[test]
    fn side_chats_keep_the_parents_archive_state_and_the_list_sort() {
        let rows = [
            child("older", 10, 5, false),
            child("newer", 30, 1, false),
            child("gone", 40, 3, true),
            child("voice-orchestrator-hidden", 50, 4, false),
        ];
        let live = select_side_chats(&rows, false, SessionListSort::LastUpdated);
        assert_eq!(
            live.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
            ["newer", "older"]
        );
        let by_created = select_side_chats(&rows, false, SessionListSort::Created);
        assert_eq!(
            by_created
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            ["older", "newer"]
        );
        let archived = select_side_chats(&rows, true, SessionListSort::LastUpdated);
        assert_eq!(
            archived
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            ["gone"]
        );
    }
}
