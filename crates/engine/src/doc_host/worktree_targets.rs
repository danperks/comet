//! When a worktree's work closes, its build caches go; a day later, so does
//! the checkout.
//!
//! The chats that just closed (archived, or workers of a task finished as
//! done or cancelled) name the worktrees they worked in; each one no other
//! live chat on this device still works in loses its build caches, in the
//! background. A sweep shortly after start and then hourly archives idle
//! workers of finished tasks, strips caches from worktrees whose chats were
//! all archived long ago, and prunes clean or forgotten checkouts. Worktrees
//! of open tasks are never touched by the sweep.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use super::{DocHost, lock};

/// How long after assembly the first sweep runs: past the boot rush, and
/// after the repos engine is wired.
const SWEEP_DELAY: Duration = Duration::from_secs(120);
/// How often the sweep runs after that.
const SWEEP_EVERY: Duration = Duration::from_secs(60 * 60);

/// Worker chats of this host's Agents: `(open, closed_only)`, where `open`
/// work on a task not yet done or cancelled and `closed_only` work only on
/// finished ones.
pub(crate) type TaskChatsHook = Arc<dyn Fn() -> (HashSet<String>, HashSet<String>) + Send + Sync>;

impl DocHost {
    /// Installed by the agent host. A second call replaces the first.
    pub(crate) fn set_task_chats(&self, hook: TaskChatsHook) {
        *lock(&self.inner.task_chats) = Some(hook);
    }

    fn task_chats(&self) -> (HashSet<String>, HashSet<String>) {
        let hook = lock(&self.inner.task_chats).clone();
        hook.map(|hook| hook()).unwrap_or_default()
    }

    /// Drop the build caches of every worktree the `closing` chats free up.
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
            tracing::info!(worktree = %worktree.display(), "worktree released; removing its build caches");
            crate::worktree_target::delete_in_background(&root, &worktree);
        }
    }

    pub(super) fn spawn_worktree_target_sweep(&self) {
        let host = self.clone();
        self.spawn_worker(async move {
            tokio::time::sleep(SWEEP_DELAY).await;
            loop {
                host.sweep_worktrees().await;
                tokio::time::sleep(SWEEP_EVERY).await;
            }
        });
    }

    /// One pass: archive idle workers of finished tasks, then strip caches
    /// from long-archived worktrees and prune the ones past
    /// [`crate::worktree_target::PRUNE_AFTER`] or forgotten by their
    /// repository, leaving open tasks' worktrees alone.
    pub(crate) async fn sweep_worktrees(&self) {
        let (Some(workspace), Some(repos)) = (self.workspace(), self.inner.repos.get().cloned())
        else {
            return;
        };
        let Ok(mut chats) = workspace.read_chats() else {
            return;
        };
        let (open, closed_only) = self.task_chats();
        let sessions = self.sessions();
        let device_id = self.device_id().to_owned();
        for chat in chats.iter_mut() {
            if chat.device_id != device_id
                || chat.archived
                || !closed_only.contains(&chat.id)
                || sessions
                    .as_ref()
                    .is_some_and(|s| s.turn_in_flight(&chat.id))
            {
                continue;
            }
            match workspace.set_chat_archived(&chat.id, true) {
                Ok(_) => {
                    tracing::info!(chat = %chat.id, "worker of a finished task archived");
                    chat.archived = true;
                }
                Err(err) => {
                    tracing::warn!(chat = %chat.id, error = %err, "finished worker not archived")
                }
            }
        }
        let root = repos.worktrees_root();
        let protected: HashSet<PathBuf> = chats
            .iter()
            .filter(|chat| chat.device_id == device_id && open.contains(&chat.id))
            .filter_map(|chat| {
                crate::worktree_target::worktree_of(
                    &root,
                    std::path::Path::new(chat.cwd.as_deref()?),
                )
            })
            .collect();
        let (stale, prunable, leftovers) = {
            let root = root.clone();
            tokio::task::spawn_blocking(move || {
                let now = chrono::Utc::now();
                let prunable = crate::worktree_target::prunable_worktrees(
                    &root, &device_id, &chats, &protected, now,
                );
                let stale: Vec<PathBuf> =
                    crate::worktree_target::stale_worktrees(&root, &device_id, &chats, now)
                        .into_iter()
                        .filter(|wt| !protected.contains(wt) && !prunable.contains(wt))
                        .collect();
                let leftovers = crate::worktree_target::prune_leftovers(&root);
                (stale, prunable, leftovers)
            })
            .await
            .unwrap_or_default()
        };
        for worktree in stale {
            tracing::info!(worktree = %worktree.display(), "worktree long archived; removing its build caches");
            crate::worktree_target::delete_in_background(&root, &worktree);
        }
        for worktree in &prunable {
            tracing::info!(worktree = %worktree.display(), "worktree archived or forgotten; pruning it");
        }
        crate::worktree_target::prune_in_background(&root, prunable, leftovers);
    }
}
