//! Pull requests named by a link — GitHub's, and Cursor Origin's — what counts
//! as a reference, and the state a host reports for one.
//!
//! The UI tints a PR link in a transcript by what the PR is doing (`zeron-ui`'s
//! `pr_ref`), and asks its engine for that state (`PullRequestState`, answered
//! with the host's `gh`; `OriginPullRequestState`, answered with its `origin`).
//! Both ends must agree on which URLs are pull requests, so the grammar lives
//! here rather than in either.
//!
//! ## What counts as a reference
//! `github.com/{owner}/{repo}/pull/{number}` and
//! `cursor.com/codebase/{org}/{repo}/pull/{number}` (each with or without
//! `www.`), only when the owner and repo segments are plausible names. Trailing
//! path (`/files`, `/commits/abc`), query and fragment are all fine — they
//! address views of the same PR. Embedded credentials disqualify a URL
//! outright, and no segment can traverse: a reference parsed here is later
//! handed to a CLI as `owner/repo` and a number, so it must never be able to
//! address anything but the pull-request endpoint of the repo it names.

use serde::{Deserialize, Serialize};

/// Longest owner/repo segment we will accept. Anything longer is not a GitHub
/// name, and this is the one bound on what ends up on a `gh` command line.
const MAX_SEGMENT_LEN: usize = 100;

pub mod methods {
    use super::PrForge;

    /// State of one GitHub pull request, asked of the host's `gh`.
    /// `{ owner, repo, number }` → `PrStateReply`. Not in the engine's
    /// `targetDeviceId` forwarding list: the desktop asks the engine it is
    /// dialed into, and a phone dials the chat's host over the relay.
    pub const PULL_REQUEST_STATE: &str = "PullRequestState";
    /// The same for a Cursor Origin pull request, asked of the host's
    /// `origin`. `{ forge: "origin", owner, repo, number }` → `PrStateReply`.
    pub const ORIGIN_PULL_REQUEST_STATE: &str = "OriginPullRequestState";

    /// The method that answers for `forge`.
    pub fn for_forge(forge: PrForge) -> &'static str {
        match forge {
            PrForge::Github => PULL_REQUEST_STATE,
            PrForge::Origin => ORIGIN_PULL_REQUEST_STATE,
        }
    }
}

/// Where a pull request lives.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrForge {
    #[default]
    Github,
    /// Cursor-hosted repos (`origin.cursor.com`), browsed at
    /// `cursor.com/codebase`.
    Origin,
}

impl PrForge {
    pub fn is_github(&self) -> bool {
        *self == Self::Github
    }

    /// `ChangeRequestSummary::provider`.
    pub fn provider(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Origin => "origin",
        }
    }
}

/// One pull request, as named by a link.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PrRef {
    /// Omitted for GitHub, so GitHub refs keep their original wire shape.
    #[serde(default, skip_serializing_if = "PrForge::is_github")]
    pub forge: PrForge,
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

impl PrRef {
    /// Cache key — also what a human would call this PR. Origin's are
    /// prefixed so an `org/repo` that exists on both forges never shares one.
    pub fn key(&self) -> String {
        match self.forge {
            PrForge::Github => format!("{}/{}#{}", self.owner, self.repo, self.number),
            PrForge::Origin => format!("origin:{}/{}#{}", self.owner, self.repo, self.number),
        }
    }

    /// Canonical URL: one string carries the repo, the number, and somewhere
    /// to click.
    pub fn url(&self) -> String {
        let base = match self.forge {
            PrForge::Github => "https://github.com",
            PrForge::Origin => "https://cursor.com/codebase",
        };
        format!("{base}/{}/{}/pull/{}", self.owner, self.repo, self.number)
    }

    /// Whether every segment is still one we would put on a command line.
    /// [`parse_pr_url`] only produces valid refs; this re-checks refs that
    /// arrived over the wire.
    pub fn is_valid(&self) -> bool {
        self.number > 0 && is_name_segment(&self.owner) && is_name_segment(&self.repo)
    }
}

/// What a pull request is doing. `Merged` and `Closed` are terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrState {
    Open,
    Draft,
    Merged,
    /// Closed without merging.
    Closed,
}

impl PrState {
    /// Can this state still change? Only open/draft can, which is what makes
    /// the UI's refresh policy cheap.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Merged | Self::Closed)
    }

    /// Fold GitHub's three fields into one state. A merged PR is merged
    /// however the other flags read; a draft is only a draft while open.
    pub fn from_github(state: &str, merged: bool, draft: bool) -> Self {
        if merged || state.eq_ignore_ascii_case("merged") {
            Self::Merged
        } else if state.eq_ignore_ascii_case("closed") {
            Self::Closed
        } else if draft {
            Self::Draft
        } else {
            Self::Open
        }
    }

    /// Origin's single `status` field. `None` for a status we do not know,
    /// rather than guessing one.
    pub fn from_origin(status: &str) -> Option<Self> {
        match status.to_ascii_lowercase().as_str() {
            "open" => Some(Self::Open),
            "draft" => Some(Self::Draft),
            "merged" => Some(Self::Merged),
            "closed" => Some(Self::Closed),
            _ => None,
        }
    }
}

/// `PullRequestState` reply. `state` is `None` when the host could not say
/// (no `gh`, not signed in, private repo, deleted PR); `retry_after_secs` is
/// set instead when GitHub rate-limited the host, so callers can back off.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrStateReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<PrState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_secs: Option<u64>,
}

/// A GitHub name segment we are willing to put on a command line.
fn is_name_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= MAX_SEGMENT_LEN
        && !segment.starts_with(['.', '-'])
        && segment
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

/// The pull request a URL names, if it names one. Pure — a `Some` here is a
/// request we are willing to MAKE, not a promise the PR exists.
pub fn parse_pr_url(url: &str) -> Option<PrRef> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(ix) => rest.split_at(ix),
        None => return None,
    };
    // Embedded credentials mean this is not a link we touch, whatever it says.
    if authority.contains('@') {
        return None;
    }
    let host = authority.split(':').next()?.trim().to_ascii_lowercase();
    let forge = match host.as_str() {
        "github.com" | "www.github.com" => PrForge::Github,
        "cursor.com" | "www.cursor.com" => PrForge::Origin,
        _ => return None,
    };
    let mut segments = path
        .split(['/', '?', '#'])
        .filter(|segment| !segment.is_empty());
    if forge == PrForge::Origin && segments.next()? != "codebase" {
        return None;
    }
    let owner = segments.next()?;
    let repo = segments.next()?;
    if segments.next()? != "pull" {
        return None;
    }
    let number: u64 = segments.next()?.parse().ok()?;
    let pr = PrRef {
        forge,
        owner: owner.to_string(),
        repo: repo.to_string(),
        number,
    };
    pr.is_valid().then_some(pr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pull_request_urls() {
        let pr = parse_pr_url("https://github.com/zeronsh/comet/pull/2335").unwrap();
        assert_eq!(
            (pr.owner.as_str(), pr.repo.as_str(), pr.number),
            ("zeronsh", "comet", 2335)
        );
        assert_eq!(pr.key(), "zeronsh/comet#2335");
        assert_eq!(pr.url(), "https://github.com/zeronsh/comet/pull/2335");

        for url in [
            "https://github.com/zeronsh/comet/pull/2335/files",
            "https://www.github.com/zeronsh/comet/pull/2335",
            "http://github.com/zeronsh/comet/pull/2335",
            "https://github.com/zeronsh/comet/pull/2335#discussion_r1",
        ] {
            assert_eq!(
                parse_pr_url(url).unwrap().key(),
                "zeronsh/comet#2335",
                "{url}"
            );
        }

        for url in [
            "https://github.com/zeronsh/comet/issues/2335",
            "https://evil-github.com/a/b/pull/1",
            "https://user:pass@github.com/a/b/pull/1",
            "github.com/a/b/pull/1",
            "https://github.com/a/b/pull/0",
            "https://github.com/-a/b/pull/1",
            "https://github.com/a/../pull/1",
            "https://cursor.com/xai/aether/pull/1",
            "https://cursor.com/codebase/xai/aether/issues/1",
            "https://cursor.com/codebase/xai/aether",
            "https://evil-cursor.com/codebase/a/b/pull/1",
            "https://user@cursor.com/codebase/a/b/pull/1",
        ] {
            assert!(parse_pr_url(url).is_none(), "{url} must not be a PR ref");
        }
    }

    #[test]
    fn parses_origin_pull_request_urls() {
        let pr = parse_pr_url("https://cursor.com/codebase/xai/appliedai-tn-gov/pull/1").unwrap();
        assert_eq!(
            (pr.forge, pr.owner.as_str(), pr.repo.as_str(), pr.number),
            (PrForge::Origin, "xai", "appliedai-tn-gov", 1)
        );
        assert_eq!(pr.key(), "origin:xai/appliedai-tn-gov#1");
        assert_eq!(
            pr.url(),
            "https://cursor.com/codebase/xai/appliedai-tn-gov/pull/1"
        );
        for url in [
            "https://www.cursor.com/codebase/xai/appliedai-tn-gov/pull/1/files",
            "https://cursor.com/codebase/xai/appliedai-tn-gov/pull/1?tab=checks",
        ] {
            assert_eq!(parse_pr_url(url).unwrap(), pr, "{url}");
        }
        assert_ne!(
            parse_pr_url("https://github.com/xai/appliedai-tn-gov/pull/1")
                .unwrap()
                .key(),
            pr.key(),
            "the same name on two forges is two PRs"
        );
    }

    #[test]
    fn github_refs_keep_their_wire_shape() {
        let github = parse_pr_url("https://github.com/a/b/pull/1").unwrap();
        assert_eq!(
            serde_json::to_value(&github).unwrap(),
            serde_json::json!({ "owner": "a", "repo": "b", "number": 1 })
        );
        let origin = parse_pr_url("https://cursor.com/codebase/a/b/pull/1").unwrap();
        let value = serde_json::to_value(&origin).unwrap();
        assert_eq!(value["forge"], "origin");
        assert_eq!(serde_json::from_value::<PrRef>(value).unwrap(), origin);
    }

    #[test]
    fn origin_statuses_fold_into_one_state() {
        assert_eq!(PrState::from_origin("open"), Some(PrState::Open));
        assert_eq!(PrState::from_origin("draft"), Some(PrState::Draft));
        assert_eq!(PrState::from_origin("MERGED"), Some(PrState::Merged));
        assert_eq!(PrState::from_origin("closed"), Some(PrState::Closed));
        assert_eq!(PrState::from_origin("queued"), None);
    }

    #[test]
    fn github_fields_fold_into_one_state() {
        assert_eq!(PrState::from_github("OPEN", false, false), PrState::Open);
        assert_eq!(PrState::from_github("open", false, true), PrState::Draft);
        assert_eq!(
            PrState::from_github("MERGED", false, false),
            PrState::Merged
        );
        assert_eq!(PrState::from_github("closed", true, true), PrState::Merged);
        assert_eq!(PrState::from_github("CLOSED", false, true), PrState::Closed);
        assert!(PrState::Merged.is_terminal() && PrState::Closed.is_terminal());
        assert!(!PrState::Open.is_terminal() && !PrState::Draft.is_terminal());
    }

    #[test]
    fn reply_round_trips_in_camel_case() {
        let reply = PrStateReply {
            state: Some(PrState::Draft),
            retry_after_secs: None,
        };
        let value = serde_json::to_value(&reply).unwrap();
        assert_eq!(value, serde_json::json!({ "state": "draft" }));
        let limited: PrStateReply =
            serde_json::from_value(serde_json::json!({ "retryAfterSecs": 60 })).unwrap();
        assert_eq!(limited.retry_after_secs, Some(60));
        assert_eq!(limited.state, None);
    }
}
