//! Archiving a chat stops it.
//!
//! The device running the chat cancels its live turn the way Cancel does,
//! which leaves the queue frozen, and the archive hook drops a pending sleep.
//! This follows the registry rather than the archive mutate, so an archive
//! from any device reaches the host. Only a chat turning archived counts; one
//! already archived when the engine starts is left alone. While a chat stays
//! archived, a sleep's wake is rejected and boot recovery does not revive it.

use std::collections::HashSet;
use std::sync::Arc;

use tokio::sync::watch;

use super::DocHost;

pub(crate) type ArchiveHook = Arc<dyn Fn(&str) + Send + Sync>;

impl DocHost {
    /// Set once at assembly; a second call is ignored.
    pub(crate) fn on_archive(&self, hook: ArchiveHook) {
        let _ = self.inner.archive.set(hook);
    }

    pub(crate) fn is_archived(&self, chat_id: &str) -> bool {
        self.workspace()
            .and_then(|ws| ws.chat(chat_id).ok().flatten())
            .is_some_and(|chat| chat.archived)
    }

    pub(super) fn spawn_archive_watcher(&self, mut chats: watch::Receiver<Vec<zeron_proto::Chat>>) {
        let host = self.clone();
        self.spawn_worker(async move {
            let mut seen = archived(&chats.borrow_and_update());
            while chats.changed().await.is_ok() {
                let now = archived(&chats.borrow_and_update());
                let closed: Vec<String> = now.difference(&seen).cloned().collect();
                seen = now;
                for chat_id in closed {
                    host.stop_archived_chat(&chat_id).await;
                }
            }
        });
    }

    async fn stop_archived_chat(&self, chat_id: &str) {
        if let Some(hook) = self.inner.archive.get() {
            hook(chat_id);
        }
        self.release_worktree_targets(std::iter::once(chat_id.to_owned()).collect());
        let Some(sessions) = self.sessions() else {
            return;
        };
        if !sessions.turn_in_flight(chat_id) {
            return;
        }
        let handle = match self.open(chat_id) {
            Ok(handle) => handle,
            Err(err) => {
                tracing::warn!(chat = %chat_id, error = %err, "failed to open archived chat to stop it");
                return;
            }
        };
        match self.interrupt_and_pause_queue(&sessions, &handle).await {
            Ok(true) => tracing::info!(chat = %chat_id, "archived chat stopped"),
            Ok(false) => {}
            Err(err) => {
                tracing::warn!(chat = %chat_id, error = %err, "failed to stop archived chat");
            }
        }
    }
}

fn archived(chats: &[zeron_proto::Chat]) -> HashSet<String> {
    chats
        .iter()
        .filter(|chat| chat.archived)
        .map(|chat| chat.id.clone())
        .collect()
}
