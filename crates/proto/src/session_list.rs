//! How the session list is drawn — Organize, Sort, the Show switches, Compact,
//! Status dot, Title first and Side chats — on the account rather than the
//! device. The
//! choices live on the synced registry `preferences/sessionList` row, one
//! LWW-clocked field each, so changing one on any device (desktop sidebar,
//! phone) reaches every other without overwriting the rest.
//!
//! A [`SessionListDisplay`] is partial: `None` is "never written". Readers
//! resolve it against [`ResolvedSessionListDisplay::default`], the desktop
//! sidebar's own defaults.

use chrono::{DateTime, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::ChatIndicator;

pub mod methods {
    /// A partial `SessionListDisplay` → `SessionListFrame`. Writes the fields
    /// that differ from the account's (unchanged ones keep their clocks).
    pub const SET_SESSION_LIST_DISPLAY: &str = "SetSessionListDisplay";
    /// Stream of `SessionListFrame`: the current value first, then one frame
    /// per change.
    pub const WATCH_SESSION_LIST_DISPLAY: &str = "WatchSessionListDisplay";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum SessionListOrganization {
    ByProject,
    ByDevice,
    #[default]
    InOneList,
    ByLastUpdated,
    ByCreated,
    ByStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum SessionListSort {
    #[default]
    LastUpdated,
    Created,
}

macro_rules! display {
    ($($field:ident: $ty:ty = $default:expr),* $(,)?) => {
        /// The account's session-list choices; `None` = never written.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct SessionListDisplay {
            $(
                #[serde(default, skip_serializing_if = "Option::is_none")]
                pub $field: Option<$ty>,
            )*
        }

        /// Every choice, with the sidebar's defaults filled in.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct ResolvedSessionListDisplay {
            $(pub $field: $ty,)*
        }

        impl Default for ResolvedSessionListDisplay {
            fn default() -> Self {
                Self { $($field: $default,)* }
            }
        }

        impl SessionListDisplay {
            /// `other`'s written fields win.
            pub fn merge(&mut self, other: Self) {
                $(if other.$field.is_some() { self.$field = other.$field; })*
            }

            /// The fields of `self` that `base` lacks or holds differently.
            pub fn changed_from(&self, base: &Self) -> Self {
                Self {
                    $($field: self.$field.filter(|v| base.$field != Some(*v)),)*
                }
            }

            pub fn is_empty(&self) -> bool {
                true $(&& self.$field.is_none())*
            }

            pub fn resolved(&self) -> ResolvedSessionListDisplay {
                let fallback = ResolvedSessionListDisplay::default();
                ResolvedSessionListDisplay {
                    $($field: self.$field.unwrap_or(fallback.$field),)*
                }
            }
        }

        impl ResolvedSessionListDisplay {
            /// Every field written: what a device seeds an empty account with.
            pub fn written(&self) -> SessionListDisplay {
                SessionListDisplay { $($field: Some(self.$field),)* }
            }
        }
    };
}

display! {
    organization: SessionListOrganization = SessionListOrganization::InOneList,
    sort: SessionListSort = SessionListSort::LastUpdated,
    show_project_label: bool = true,
    show_machine_label: bool = true,
    title_first: bool = false,
    status_dot: bool = false,
    compact: bool = true,
    show_project_icon: bool = true,
    show_harness: bool = true,
    show_branch: bool = true,
    show_pull_request: bool = true,
    show_activity: bool = true,
    show_remote_icon: bool = true,
    show_side_chats: bool = true,
}

impl SessionListDisplay {
    /// Read a registry row's fields one at a time, so a value this build
    /// cannot parse (a newer organization) costs only that field.
    pub fn from_fields(fields: &Map<String, Value>) -> Self {
        let mut out = Self::default();
        for (key, value) in fields {
            let one = Value::Object(Map::from_iter([(key.clone(), value.clone())]));
            if let Ok(field) = serde_json::from_value::<Self>(one) {
                out.merge(field);
            }
        }
        out
    }

    /// The written fields as registry row fields.
    pub fn to_fields(&self) -> Map<String, Value> {
        match serde_json::to_value(self) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }
}

/// WatchSessionListDisplay frame: the synced choices plus whether the
/// replica has heard from the server (clients seed an empty account only
/// when `ready`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionListFrame {
    #[serde(default)]
    pub display: SessionListDisplay,
    #[serde(default)]
    pub ready: bool,
}

/// The fixed groups Last updated, Created and Status file sessions under, in
/// list order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionBucket {
    Today,
    Yesterday,
    LastWeek,
    Older,
    NeedsAttention,
    Working,
    Unread,
    Done,
}

impl SessionBucket {
    pub const ORDER: [Self; 8] = [
        Self::Today,
        Self::Yesterday,
        Self::LastWeek,
        Self::Older,
        Self::NeedsAttention,
        Self::Working,
        Self::Unread,
        Self::Done,
    ];

    /// Calendar days in `now`'s zone rather than elapsed hours, so last
    /// night's session is "Yesterday" even at half past midnight.
    pub fn by_age<Tz: TimeZone>(at: &DateTime<Tz>, now: &DateTime<Tz>) -> Self {
        match now
            .date_naive()
            .signed_duration_since(at.date_naive())
            .num_days()
        {
            ..=0 => Self::Today,
            1 => Self::Yesterday,
            2..=6 => Self::LastWeek,
            _ => Self::Older,
        }
    }

    pub fn by_status(status: ChatIndicator) -> Self {
        match status {
            ChatIndicator::AwaitingInput | ChatIndicator::Errored => Self::NeedsAttention,
            ChatIndicator::Working | ChatIndicator::Waiting => Self::Working,
            ChatIndicator::Completed => Self::Unread,
            ChatIndicator::Idle => Self::Done,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Today => "today",
            Self::Yesterday => "yesterday",
            Self::LastWeek => "last-7-days",
            Self::Older => "older",
            Self::NeedsAttention => "needs-attention",
            Self::Working => "working",
            Self::Unread => "unread",
            Self::Done => "done",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Today => "Today",
            Self::Yesterday => "Yesterday",
            Self::LastWeek => "Last 7 days",
            Self::Older => "Older",
            Self::NeedsAttention => "Needs attention",
            Self::Working => "Working",
            Self::Unread => "Unread",
            Self::Done => "Done",
        }
    }

    /// Last updated opens on Today and Yesterday; the rest start folded.
    pub fn collapsed_by_default(self, organization: SessionListOrganization) -> bool {
        organization == SessionListOrganization::ByLastUpdated
            && matches!(self, Self::LastWeek | Self::Older)
    }

    pub fn rank(self) -> usize {
        Self::ORDER.iter().position(|b| *b == self).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{FixedOffset, TimeDelta};
    use serde_json::json;

    #[test]
    fn fields_round_trip_and_unknown_values_cost_only_their_field() {
        let display = SessionListDisplay {
            organization: Some(SessionListOrganization::ByLastUpdated),
            compact: Some(false),
            ..Default::default()
        };
        let fields = display.to_fields();
        assert_eq!(
            Value::Object(fields.clone()),
            json!({"organization": "byLastUpdated", "compact": false})
        );
        assert_eq!(SessionListDisplay::from_fields(&fields), display);

        let mut newer = fields;
        newer.insert("sort".into(), json!("byColour"));
        newer.insert("someFutureSwitch".into(), json!(true));
        assert_eq!(SessionListDisplay::from_fields(&newer), display);
    }

    #[test]
    fn changed_from_keeps_only_new_values() {
        let base = SessionListDisplay {
            compact: Some(true),
            status_dot: Some(false),
            ..Default::default()
        };
        let next = SessionListDisplay {
            compact: Some(true),
            status_dot: Some(true),
            title_first: Some(true),
            ..Default::default()
        };
        assert_eq!(
            next.changed_from(&base),
            SessionListDisplay {
                status_dot: Some(true),
                title_first: Some(true),
                ..Default::default()
            }
        );
        assert!(base.changed_from(&base).is_empty());
    }

    #[test]
    fn unwritten_fields_resolve_to_the_sidebar_defaults() {
        let display = SessionListDisplay {
            status_dot: Some(true),
            ..Default::default()
        };
        let resolved = display.resolved();
        assert!(resolved.status_dot);
        assert!(resolved.compact);
        assert_eq!(resolved.organization, SessionListOrganization::InOneList);
        assert_eq!(resolved.written().resolved(), resolved);
    }

    #[test]
    fn ages_count_calendar_days() {
        let tz = FixedOffset::east_opt(3600).unwrap();
        let now = tz.with_ymd_and_hms(2026, 10, 7, 0, 30, 0).unwrap();
        assert_eq!(SessionBucket::by_age(&now, &now), SessionBucket::Today);
        let late = now - TimeDelta::hours(1);
        assert_eq!(SessionBucket::by_age(&late, &now), SessionBucket::Yesterday);
        let week = now - TimeDelta::days(3);
        assert_eq!(SessionBucket::by_age(&week, &now), SessionBucket::LastWeek);
        let old = now - TimeDelta::days(30);
        assert_eq!(SessionBucket::by_age(&old, &now), SessionBucket::Older);
        assert!(SessionBucket::Older.collapsed_by_default(SessionListOrganization::ByLastUpdated));
        assert!(!SessionBucket::Older.collapsed_by_default(SessionListOrganization::ByCreated));
        assert!(
            !SessionBucket::Yesterday.collapsed_by_default(SessionListOrganization::ByLastUpdated)
        );
    }
}
