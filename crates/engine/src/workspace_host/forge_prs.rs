//! Resolve the PRs Forge hosts stamped on their chat rows (`prUrl`) with this
//! host's `gh` (or `origin`, for Cursor Origin PRs), onto the synced
//! `preferences/forgePullRequests` row, and stream that row
//! (`WatchForgePullRequests`) for the sidebar's badges.
//!
//! Every Zeron engine with `gh` takes part; the row's per-chat LWW fields
//! make two resolving the same PR harmless. Merged and closed PRs are never
//! asked again; open ones every [`OPEN_STATE_TTL_MS`]. Archived chats' PRs
//! are dropped from the row, and found again if the chat is unarchived.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::stream::BoxStream;
use zeron_proto::forge_prs::{ForgePullRequest, ForgePullRequestsFrame, methods};
use zeron_proto::pr::{PrForge, parse_pr_url};
use zeron_rpc::{RpcError, RpcReply};

use super::{WorkspaceHost, WorkspaceHostInner, lock};
use crate::source_control::ChangeRequestError;
use crate::source_control::pr_state::state_of;

/// Between passes, and before the first (the registry syncs first).
const PASS_INTERVAL: Duration = Duration::from_secs(60);
/// `gh` calls per pass, so a first sync of many stamped chats spreads out.
const MAX_PER_PASS: usize = 12;
/// A PR `gh` could not answer for (no access, deleted) waits this long.
const FAILURE_RETRY_MS: i64 = 30 * 60 * 1000;
/// No `gh`, not signed in, or rate limited: the whole resolver waits.
const BACKOFF_MS: i64 = 30 * 60 * 1000;

pub fn handles(method: &str) -> bool {
    method == methods::WATCH_FORGE_PULL_REQUESTS
}

pub fn handle_rpc(
    workspace: &WorkspaceHost,
    method: &str,
    _params: serde_json::Value,
) -> Result<RpcReply, RpcError> {
    match method {
        methods::WATCH_FORGE_PULL_REQUESTS => {
            let frames = workspace
                .watch_forge_pull_requests()
                .filter_map(|frame| async move { serde_json::to_value(frame).ok() });
            Ok(RpcReply::Stream(frames.boxed()))
        }
        other => Err(RpcError::UnknownMethod(other.to_string())),
    }
}

impl WorkspaceHost {
    /// The current map, then one frame per change.
    pub fn watch_forge_pull_requests(&self) -> BoxStream<'static, ForgePullRequestsFrame> {
        let changes = self.inner.changed_tx.subscribe();
        let weak = Arc::downgrade(&self.inner);
        futures::stream::unfold(
            (changes, weak, None::<ForgePullRequestsFrame>),
            |(mut changes, weak, last)| async move {
                loop {
                    if last.is_some() && changes.changed().await.is_err() {
                        return None;
                    }
                    let inner = weak.upgrade()?;
                    let current = ForgePullRequestsFrame {
                        prs: lock(&inner.reg).forge_pull_requests(),
                    };
                    drop(inner);
                    if last.as_ref() != Some(&current) {
                        return Some((current.clone(), (changes, weak, Some(current))));
                    }
                }
            },
        )
        .boxed()
    }
}

/// Run the resolver for the life of `workspace`.
pub(crate) fn start(workspace: &WorkspaceHost) {
    let weak = Arc::downgrade(&workspace.inner);
    tokio::spawn(async move {
        let mut failed: HashMap<String, i64> = HashMap::new();
        let mut paused_until: HashMap<PrForge, i64> = HashMap::new();
        loop {
            tokio::time::sleep(PASS_INTERVAL).await;
            let Some(inner) = weak.upgrade() else { return };
            let now = now_ms();
            if !synced(&inner) {
                continue;
            }
            let paused = |forge: &PrForge, paused_until: &HashMap<PrForge, i64>| {
                paused_until.get(forge).is_some_and(|until| now < *until)
            };
            let due = due(&inner, &failed, now, |url| {
                parse_pr_url(url).is_some_and(|pr| paused(&pr.forge, &paused_until))
            });
            drop(inner);
            let mut resolved = BTreeMap::new();
            for (chat, url) in due {
                let Some(pr) = parse_pr_url(&url) else {
                    failed.insert(url, i64::MAX);
                    continue;
                };
                if paused(&pr.forge, &paused_until) {
                    continue;
                }
                match state_of(&pr).await {
                    Ok(state) => {
                        failed.remove(&url);
                        let resolved_pr = ForgePullRequest {
                            chat_id: chat.clone(),
                            url,
                            number: pr.number,
                            state,
                            checked_at_ms: now_ms(),
                        };
                        resolved.insert(chat, resolved_pr);
                    }
                    Err(
                        ChangeRequestError::CliUnavailable
                        | ChangeRequestError::Authentication
                        | ChangeRequestError::RateLimited,
                    ) => {
                        paused_until.insert(pr.forge, now_ms() + BACKOFF_MS);
                    }
                    Err(error) => {
                        tracing::debug!(%error, %url, "forge PR unresolved");
                        failed.insert(url, now_ms() + FAILURE_RETRY_MS);
                    }
                }
            }
            let Some(inner) = weak.upgrade() else { return };
            // Archived and deleted chats show no badge, so their PRs are
            // dropped; unarchiving one finds nothing held and resolves it
            // again on the next pass.
            WorkspaceHost { inner }.mutate(|doc| {
                let wrote = !resolved.is_empty() && doc.set_forge_pull_requests(&resolved);
                let active = doc
                    .forge_pr_urls()
                    .into_iter()
                    .map(|(chat, _)| chat)
                    .collect();
                doc.prune_forge_pull_requests(&active) || wrote
            });
        }
    });
}

/// Stamped chats whose PR is unknown or stale, skipping recent failures and
/// forges whose CLI is backing off.
fn due(
    inner: &WorkspaceHostInner,
    failed: &HashMap<String, i64>,
    now: i64,
    paused: impl Fn(&str) -> bool,
) -> Vec<(String, String)> {
    let reg = lock(&inner.reg);
    let held = reg.forge_pull_requests();
    reg.forge_pr_urls()
        .into_iter()
        .filter(|(_, url)| failed.get(url).is_none_or(|retry_at| now >= *retry_at))
        .filter(|(_, url)| !paused(url))
        .filter(|(chat, url)| held.get(chat).is_none_or(|pr| pr.is_stale(url, now)))
        .take(MAX_PER_PASS)
        .collect()
}

/// Edge-less, or the registry heard from the server this boot: before that
/// the held resolutions are not known yet, and every PR would look due.
fn synced(inner: &WorkspaceHostInner) -> bool {
    inner.config.edge.is_none()
        || lock(&inner.room)
            .as_ref()
            .is_some_and(|room| room.stats().synced)
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
