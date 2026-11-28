//! Pull requests of chats hosted by Forge engines.
//!
//! A Forge host stamps the PR a session is about onto its chat row
//! (`prUrl`) instead of answering `WatchCheckoutChangeRequest`. A Zeron
//! engine with `gh` resolves those URLs and keeps the results on one synced
//! registry row, `preferences/forgePullRequests`, one field per chat, so
//! every device (phones included, which have no `gh`) can draw the badge.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::pr::{PrForge, PrState, parse_pr_url};
use crate::{ChangeRequestState, ChangeRequestSummary};

pub mod methods {
    /// Stream of `ForgePullRequestsFrame`: the current map first, then one
    /// frame per change.
    pub const WATCH_FORGE_PULL_REQUESTS: &str = "WatchForgePullRequests";
}

/// How long an open (or draft) PR's state is trusted before it is asked
/// again. Merged and closed are never re-asked.
pub const OPEN_STATE_TTL_MS: i64 = 10 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgePullRequest {
    pub chat_id: String,
    pub url: String,
    pub number: u64,
    pub state: PrState,
    pub checked_at_ms: i64,
}

impl ForgePullRequest {
    /// The registry field holding this chat's PR. Registry field names are
    /// letters and digits only, so the chat id's punctuation is dropped; the
    /// value carries the id itself.
    pub fn field_key(chat_id: &str) -> String {
        let mut key = String::from("c");
        key.extend(chat_id.chars().filter(char::is_ascii_alphanumeric).take(63));
        key
    }

    /// Whether `url` (the chat's current `prUrl`) needs asking again.
    pub fn is_stale(&self, url: &str, now_ms: i64) -> bool {
        self.url != url
            || (!self.state.is_terminal() && now_ms - self.checked_at_ms >= OPEN_STATE_TTL_MS)
    }

    /// The sidebar badge's shape. Drafts read as open there.
    pub fn summary(&self) -> ChangeRequestSummary {
        let pr = parse_pr_url(&self.url);
        ChangeRequestSummary {
            provider: pr
                .as_ref()
                .map_or(PrForge::Github, |pr| pr.forge)
                .provider()
                .into(),
            number: self.number,
            title: pr
                .map(|pr| format!("{}/{}#{}", pr.owner, pr.repo, pr.number))
                .unwrap_or_default(),
            url: self.url.clone(),
            state: match self.state {
                PrState::Open | PrState::Draft => ChangeRequestState::Open,
                PrState::Merged => ChangeRequestState::Merged,
                PrState::Closed => ChangeRequestState::Closed,
            },
            base_ref: String::new(),
            head_ref: String::new(),
            signals: None,
        }
    }
}

/// WatchForgePullRequests frame: resolved PRs by chat id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgePullRequestsFrame {
    #[serde(default)]
    pub prs: BTreeMap<String, ForgePullRequest>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pr(state: PrState, checked_at_ms: i64) -> ForgePullRequest {
        ForgePullRequest {
            chat_id: "06339784-d569-42f2-9e34-751f3bee0972".into(),
            url: "https://github.com/xai-org/backoffice/pull/431".into(),
            number: 431,
            state,
            checked_at_ms,
        }
    }

    #[test]
    fn open_prs_go_stale_terminal_ones_never_do() {
        let url = "https://github.com/xai-org/backoffice/pull/431";
        assert!(!pr(PrState::Open, 0).is_stale(url, OPEN_STATE_TTL_MS - 1));
        assert!(pr(PrState::Open, 0).is_stale(url, OPEN_STATE_TTL_MS));
        assert!(!pr(PrState::Merged, 0).is_stale(url, i64::MAX));
        assert!(pr(PrState::Merged, 0).is_stale("https://github.com/a/b/pull/1", 0));
    }

    #[test]
    fn field_keys_are_registry_safe() {
        let key = ForgePullRequest::field_key("06339784-d569-42f2-9e34-751f3bee0972");
        assert_eq!(key, "c06339784d56942f29e34751f3bee0972");
        assert!(key.len() <= 64 && key.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_eq!(ForgePullRequest::field_key(&"x".repeat(200)).len(), 64);
    }

    #[test]
    fn summary_reads_drafts_as_open() {
        let summary = pr(PrState::Draft, 0).summary();
        assert_eq!(summary.state, ChangeRequestState::Open);
        assert_eq!(summary.number, 431);
        assert_eq!(summary.title, "xai-org/backoffice#431");
        assert_eq!(summary.provider, "github");
    }

    #[test]
    fn origin_prs_summarize_as_origin() {
        let summary = ForgePullRequest {
            url: "https://cursor.com/codebase/xai/aether/pull/12".into(),
            number: 12,
            ..pr(PrState::Open, 0)
        }
        .summary();
        assert_eq!(summary.provider, "origin");
        assert_eq!(summary.title, "xai/aether#12");
    }
}
