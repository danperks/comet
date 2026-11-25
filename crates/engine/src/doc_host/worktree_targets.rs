//! When a worktree's work closes, its build cache goes.
//!
//! The chats that just closed (archived, or workers of a task finished as
//! done or cancelled) name the worktrees they worked in; each one no other
//! live chat on this device still works in loses its `target/`, in the
//! background. A sweep shortly after start catches worktrees whose chats
//! were all archived while the engine was down, or long ago.

use std::collections::HashSet;
use std::time::Duration;

use super::DocHost;

/// How long after assembly the start-up sweep runs: past the boot rush, and
/// after the repos engine is wired.
const SWEEP_DELAY: Duration = Duration::from_secs(120);

impl DocHost {
    /// Drop the `target/` of every worktree the `closing` chats free up.
    /// Nothing happens for chats hosted elsewhere or outside a worktree.
    pub(crate) fn release_worktree_targets(&self, closing: HashSet<String>) {
        let (Some(workspace), Some(repos)) = (self.workspace(), self.inner.repos.get()) else {
            return;
        };
        let chats = match workspace.read_chats() {
            Ok(chats) => chats,
            Err(err) => {
                tracing::warn!(error = %err, "worktree target release: chats unreadable");
                return;
            }
        };
        let root = repos.worktrees_root();
        for worktree in
            crate::worktree_target::released_worktrees(&root, self.device_id(), &chats, &closing)
        {
            tracing::info!(worktree = %worktree.display(), "worktree released; removing its target");
            crate::worktree_target::delete_in_background(&root, &worktree);
        }
    }

    /// One pass over the worktrees root: a `target/` whose worktree's chats
    /// are all archived and long quiet is removed.
    pub(super) fn spawn_worktree_target_sweep(&self) {
        let host = self.clone();
        self.spawn_worker(async move {
            tokio::time::sleep(SWEEP_DELAY).await;
            let (Some(workspace), Some(repos)) = (host.workspace(), host.inner.repos.get()) else {
                return;
            };
            let Ok(chats) = workspace.read_chats() else {
                return;
            };
            let root = repos.worktrees_root();
            let device_id = host.device_id().to_owned();
            let stale = tokio::task::spawn_blocking(move || {
                crate::worktree_target::stale_worktrees(
                    &root,
                    &device_id,
                    &chats,
                    chrono::Utc::now(),
                )
                .into_iter()
                .map(|worktree| (root.clone(), worktree))
                .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default();
            for (root, worktree) in stale {
                tracing::info!(worktree = %worktree.display(), "worktree long archived; removing its target");
                crate::worktree_target::delete_in_background(&root, &worktree);
            }
        });
    }
}
