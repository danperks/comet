//! Pull request badges for chats hosted by Forge engines (the fork's
//! `forge-prs`; an Origin pull request's badge comes the same way,
//! `origin-prs`).
//!
//! A Forge host stamps the pull request a session is about on its chat row
//! rather than answering `WatchCheckoutChangeRequest`; an engine that can
//! ask (it has `gh`, or `origin`) resolves each stamp and keeps the answers
//! on the synced registry. `WatchForgePullRequests` streams them: the whole
//! map by chat, then again on each change. The window lays them under what
//! its own watches heard ([`laid_over`]): a chat's badge is the stamped pull
//! request only where no checkout's watch answered with one. The stamp's
//! address is also what that watch is asked about first
//! (`crate::pr_watch_load`).

use serde_json::{Map, Value as Json, json};
use zeron_proto::forge_prs::ForgePullRequestsFrame;
use zeron_proto::pr::{PrState, parse_pr_url};

pub use zeron_proto::forge_prs::methods::WATCH_FORGE_PULL_REQUESTS as WATCH;

/// A frame of the stream as a plugin reads pull requests
/// (`plugins::github::summary`'s shape), by chat: `{ number, title, url,
/// state, base, head }`. The registry keeps no title or branches: its title
/// is what it's called (`owner/repo#12`). A draft is said (the badge has
/// one). `None` for a frame that isn't one: what was heard before stands.
pub fn summaries(frame: &Json) -> Option<Map<String, Json>> {
    let frame: ForgePullRequestsFrame = serde_json::from_value(frame.clone()).ok()?;
    Some(
        frame
            .prs
            .into_iter()
            .map(|(chat, pr)| {
                let title = parse_pr_url(&pr.url).map(|at| format!("{}/{}#{}", at.owner, at.repo, at.number)).unwrap_or_default();
                let state = match pr.state {
                    PrState::Open => "open",
                    PrState::Draft => "draft",
                    PrState::Merged => "merged",
                    PrState::Closed => "closed",
                };
                (chat, json!({ "number": pr.number, "title": title, "url": pr.url, "state": state, "base": "", "head": "" }))
            })
            .collect(),
    )
}

/// What a plugin hears of the sessions it shows (`heard`: each session's
/// pull request as its checkout's watch said, `false` for none) with the
/// stamped ones (`forge`) under it: one fills in only where no watch
/// answered with a pull request.
pub fn laid_over(heard: &Map<String, Json>, forge: &Map<String, Json>) -> Map<String, Json> {
    let mut out = heard.clone();
    for (chat, pr) in forge {
        if !out.get(chat).is_some_and(Json::is_object) {
            out.insert(chat.clone(), pr.clone());
        }
    }
    out
}

/// The address stamped for `chat`.
pub fn url(forge: &Map<String, Json>, chat: &str) -> Option<String> {
    forge.get(chat)?["url"].as_str().filter(|u| !u.is_empty()).map(str::to_owned)
}

/// What `prs` (pull requests by chat, as a plugin reads them: a watch's or
/// the stamped ones) says of the pull request `key` names (`PrRef::key`),
/// for a link to it elsewhere (`crate::forge_pr_links`). A checkout's watch
/// knows no draft: its open one may be one.
pub fn state_in(prs: &Map<String, Json>, key: &str) -> Option<PrState> {
    prs.values().find_map(|pr| {
        let named = parse_pr_url(pr["url"].as_str()?)?;
        if named.key() != key {
            return None;
        }
        match pr["state"].as_str()? {
            "open" => Some(PrState::Open),
            "draft" => Some(PrState::Draft),
            "merged" => Some(PrState::Merged),
            "closed" => Some(PrState::Closed),
            _ => None,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame() -> Json {
        json!({ "prs": {
            "c1": { "chatId": "c1", "url": "https://github.com/xai-org/backoffice/pull/431", "number": 431, "state": "merged", "checkedAtMs": 0 },
            "c2": { "chatId": "c2", "url": "https://cursor.com/codebase/acme/zeron/pull/7", "number": 7, "state": "draft", "checkedAtMs": 5 },
        } })
    }

    #[test]
    fn a_stamped_pull_request_reads_as_a_watched_one_does() {
        let prs = summaries(&frame()).unwrap();
        assert_eq!(
            prs["c1"],
            json!({ "number": 431, "title": "xai-org/backoffice#431", "url": "https://github.com/xai-org/backoffice/pull/431", "state": "merged", "base": "", "head": "" })
        );
        // Origin's, and a draft said as one.
        assert_eq!((prs["c2"]["state"].as_str(), prs["c2"]["title"].as_str()), (Some("draft"), Some("acme/zeron#7")));
        assert_eq!(url(&prs, "c2").as_deref(), Some("https://cursor.com/codebase/acme/zeron/pull/7"));
        assert_eq!(url(&prs, "c3"), None);
        // None stamped: an empty map (the badges go). Not a frame: nothing.
        assert_eq!(summaries(&json!({ "prs": {} })), Some(Map::new()));
        assert_eq!(summaries(&json!({})), Some(Map::new()));
        assert_eq!(summaries(&json!({ "prs": { "c1": { "state": "odd" } } })), None);
    }

    /// A link to a chat's own pull request reads the state its badge has.
    #[test]
    fn a_pull_request_already_heard_of_is_found_by_what_names_it() {
        let forge = summaries(&frame()).unwrap();
        assert_eq!(state_in(&forge, "xai-org/backoffice#431"), Some(PrState::Merged));
        assert_eq!(state_in(&forge, "origin:acme/zeron#7"), Some(PrState::Draft));
        // The same numbers on the other forge, another repository: not it.
        assert_eq!(state_in(&forge, "acme/zeron#7"), None);
        assert_eq!(state_in(&forge, "xai-org/backoffice#432"), None);
        // A watch's answer, by any of its addresses; a chat with none.
        let mut heard = Map::new();
        heard.insert("c1".into(), json!(false));
        heard.insert("c2".into(), json!({ "number": 90, "title": "Host's", "url": "https://github.com/xai-org/backoffice/pull/90/files", "state": "open", "base": "main", "head": "feature/pr" }));
        assert_eq!(state_in(&heard, "xai-org/backoffice#90"), Some(PrState::Open));
        assert_eq!(state_in(&heard, "xai-org/backoffice#431"), None);
    }

    // (The GPUI app's own, crates/ui forge_prs.rs.)
    #[test]
    fn a_forge_pr_fills_in_only_where_no_host_answered() {
        let forge = summaries(&frame()).unwrap();
        // Nothing heard of the chat, or its host's watch said none: the
        // stamped one shows.
        let shown = laid_over(&Map::new(), &forge);
        assert_eq!((shown["c1"]["number"].as_u64(), shown["c1"]["state"].as_str()), (Some(431), Some("merged")));
        let mut heard = Map::new();
        heard.insert("c1".into(), json!(false));
        heard.insert("other".into(), json!(false));
        let shown = laid_over(&heard, &forge);
        assert_eq!(shown["c1"]["number"], 431);
        assert_eq!(shown["other"], json!(false), "a chat with none stamped: as heard");
        // Its host answered: the host's own wins.
        heard.insert("c1".into(), json!({ "number": 90, "title": "Host's", "url": "https://github.com/xai-org/backoffice/pull/90", "state": "open", "base": "main", "head": "feature/pr" }));
        let shown = laid_over(&heard, &forge);
        assert_eq!(shown["c1"]["number"], 90, "a host's own answer wins");
        assert_eq!(shown["c2"]["number"], 7);
    }
}
